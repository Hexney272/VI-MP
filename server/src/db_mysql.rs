//! What MySQL has around its tables, for resources that look at it or change a table as MySQL does (db.rs has the
//! queries themselves). FiveM's frameworks do both when they start, to bring an older server's tables up to date.
//!
//! - `information_schema`: TABLES, COLUMNS and STATISTICS, as views of a database of its own in memory over SQLite's
//!   PRAGMAs. The types are those the tables were declared with.
//! - `SHOW TABLES`, `SHOW COLUMNS`, `SHOW INDEX` and `DESCRIBE`, from those views.
//! - ALTER TABLE's MODIFY and CHANGE of a column, ADD of a PRIMARY KEY or a CONSTRAINT, ADD and DROP of a KEY, and several
//!   changes in one statement (phpMyAdmin's exports are made of these). SQLite cannot change a column or a key: the table
//!   is made anew with its rows, indexes and triggers, in one transaction.
//! - `INSERT INTO t SET a = 1, b = 2`.

use crate::db::{column, find_word, matching, split_top, strip_prefix_lengths, word_at};
use rusqlite::functions::FunctionFlags;
use rusqlite::Connection;

/// What DATABASE() and TABLE_SCHEMA say.
const NAME: &str = "vimp";
/// What VERSION() says: a MySQL whose COLUMN_DEFAULT is the value without quotes, as here.
const VERSION: &str = "8.0.0-vimp";

const VIEWS: &str = r#"
CREATE VIEW information_schema.TABLES AS
SELECT 'def' AS TABLE_CATALOG, database() AS TABLE_SCHEMA, name AS TABLE_NAME,
       CASE type WHEN 'view' THEN 'VIEW' ELSE 'BASE TABLE' END AS TABLE_TYPE,
       CASE type WHEN 'view' THEN NULL ELSE 'InnoDB' END AS ENGINE,
       CASE type WHEN 'view' THEN NULL ELSE 'utf8mb4_general_ci' END AS TABLE_COLLATION, '' AS TABLE_COMMENT
FROM pragma_table_list
WHERE schema = 'main' AND type IN ('table', 'view') AND name NOT LIKE 'sqlite\_%' ESCAPE '\' AND name <> 'vimp_kvp' COLLATE NOCASE;
CREATE VIEW information_schema.STATISTICS AS
SELECT TABLE_CATALOG, TABLE_SCHEMA, TABLE_NAME, NON_UNIQUE, TABLE_SCHEMA AS INDEX_SCHEMA, INDEX_NAME, SEQ_IN_INDEX, COLUMN_NAME,
       'A' AS COLLATION, NULL AS CARDINALITY, NULL AS SUB_PART, NULL AS PACKED, NULLABLE, 'BTREE' AS INDEX_TYPE
FROM (
  SELECT t.TABLE_CATALOG, t.TABLE_SCHEMA, t.TABLE_NAME, 1 - i."unique" AS NON_UNIQUE,
         CASE WHEN i.origin = 'pk' THEN 'PRIMARY' ELSE vimp_index_name(t.TABLE_NAME, i.name, i.origin) END AS INDEX_NAME,
         c.seqno + 1 AS SEQ_IN_INDEX, c.name AS COLUMN_NAME,
         (SELECT CASE WHEN x."notnull" OR x.pk THEN '' ELSE 'YES' END FROM pragma_table_xinfo(t.TABLE_NAME, 'main') x WHERE x.cid = c.cid) AS NULLABLE
  FROM information_schema.TABLES t, pragma_index_list(t.TABLE_NAME, 'main') i, pragma_index_info(i.name, 'main') c
  WHERE c.name IS NOT NULL
  UNION ALL
  SELECT t.TABLE_CATALOG, t.TABLE_SCHEMA, t.TABLE_NAME, 0, 'PRIMARY', c.pk, c.name, ''
  FROM information_schema.TABLES t, pragma_table_xinfo(t.TABLE_NAME, 'main') c
  WHERE c.pk > 0 AND NOT EXISTS (SELECT 1 FROM pragma_index_list(t.TABLE_NAME, 'main') i WHERE i.origin = 'pk')
);
CREATE VIEW information_schema.COLUMNS AS
SELECT t.TABLE_CATALOG, t.TABLE_SCHEMA, t.TABLE_NAME, c.name AS COLUMN_NAME, c.cid + 1 AS ORDINAL_POSITION,
       vimp_default(c.dflt_value) AS COLUMN_DEFAULT, CASE WHEN c."notnull" OR c.pk THEN 'NO' ELSE 'YES' END AS IS_NULLABLE,
       vimp_type(c.type, 'type') AS DATA_TYPE, vimp_type(c.type, 'chars') AS CHARACTER_MAXIMUM_LENGTH,
       vimp_type(c.type, 'precision') AS NUMERIC_PRECISION, vimp_type(c.type, 'scale') AS NUMERIC_SCALE,
       CASE WHEN vimp_type(c.type, 'text') THEN 'utf8mb4' END AS CHARACTER_SET_NAME,
       CASE WHEN vimp_type(c.type, 'text') THEN 'utf8mb4_general_ci' END AS COLLATION_NAME,
       vimp_type(c.type, 'full') AS COLUMN_TYPE,
       CASE WHEN c.pk THEN 'PRI'
            WHEN EXISTS (SELECT 1 FROM pragma_index_list(t.TABLE_NAME, 'main') i WHERE i."unique" AND
                         (SELECT group_concat(n.name, char(0)) FROM pragma_index_info(i.name, 'main') n) = c.name) THEN 'UNI'
            WHEN EXISTS (SELECT 1 FROM pragma_index_list(t.TABLE_NAME, 'main') i, pragma_index_info(i.name, 'main') n
                         WHERE n.seqno = 0 AND n.name = c.name) THEN 'MUL'
            ELSE '' END AS COLUMN_KEY,
       CASE WHEN c.pk AND upper(c.type) = 'INTEGER' AND
                 (SELECT count(*) FROM pragma_table_xinfo(t.TABLE_NAME, 'main') p WHERE p.pk) = 1 THEN 'auto_increment' ELSE '' END AS EXTRA,
       '' AS COLUMN_COMMENT
FROM information_schema.TABLES t, pragma_table_xinfo(t.TABLE_NAME, 'main') c;
"#;

/// A declared type in MySQL's words: its name, and what is in its parentheses.
fn type_of(decl: &str) -> (String, Vec<i64>) {
    let d = decl.trim().to_ascii_lowercase();
    let (name, args) = match d.split_once('(') {
        Some((n, a)) => (n.trim().to_string(), a.split(')').next().unwrap_or("").split(',').filter_map(|x| x.trim().parse().ok()).collect()),
        None => (d.clone(), Vec::new()),
    };
    let name = match name.split_whitespace().next().unwrap_or("") {
        "integer" => "int",
        "bool" | "boolean" => "tinyint",
        "numeric" | "dec" => "decimal",
        "real" => "double",
        "character" => "char",
        n => n,
    };
    (name.to_string(), args)
}

fn is_text(name: &str) -> bool {
    matches!(name, "varchar" | "char" | "tinytext" | "text" | "mediumtext" | "longtext" | "enum" | "set" | "json")
}

fn type_part(decl: &str, part: &str) -> Option<rusqlite::types::Value> {
    use rusqlite::types::Value;
    let (name, args) = type_of(decl);
    let int = |v: i64| Some(Value::Integer(v));
    match part {
        "type" => Some(Value::Text(name)),
        "text" => int(is_text(&name) as i64),
        "full" => {
            let args: Vec<String> = args.iter().map(i64::to_string).collect();
            Some(Value::Text(if args.is_empty() { name } else { format!("{name}({})", args.join(",")) }))
        }
        "chars" => match name.as_str() {
            "varchar" | "char" => int(args.first().copied().unwrap_or(1)),
            "tinytext" => int(255),
            "text" => int(65_535),
            "mediumtext" => int(16_777_215),
            "longtext" | "json" => int(4_294_967_295),
            _ => None,
        },
        "precision" => match name.as_str() {
            "tinyint" => int(3),
            "smallint" => int(5),
            "mediumint" => int(7),
            "int" => int(10),
            "bigint" => int(19),
            "float" => int(12),
            "double" => int(22),
            "decimal" => int(args.first().copied().unwrap_or(10)),
            _ => None,
        },
        "scale" => match name.as_str() {
            "tinyint" | "smallint" | "mediumint" | "int" | "bigint" => int(0),
            "decimal" => int(args.get(1).copied().unwrap_or(0)),
            _ => None,
        },
        _ => None,
    }
}

/// A default as SQLite keeps it (its SQL) as MySQL's COLUMN_DEFAULT: the value itself.
fn default_value(sql: &str) -> Option<String> {
    let s = sql.trim();
    let bare = s.strip_prefix('(').and_then(|x| x.strip_suffix(')')).unwrap_or(s).trim();
    if bare.eq_ignore_ascii_case("NULL") {
        return None;
    }
    for q in ['\'', '"'] {
        if bare.len() >= 2 && bare.starts_with(q) && bare.ends_with(q) {
            return Some(bare[1..bare.len() - 1].replace(&format!("{q}{q}"), &q.to_string()));
        }
    }
    Some(bare.to_string())
}

/// MySQL's name of an index. One of a CREATE TABLE's `KEY` lines is "table_name" here (db.rs, `statement`), always in
/// double quotes; one a script made has the name it gave.
fn index_name(c: &Connection, table: &str, name: &str, origin: &str) -> String {
    let short = name.get(..table.len()).filter(|p| p.eq_ignore_ascii_case(table)).and_then(|_| name[table.len()..].strip_prefix('_'));
    match short {
        Some(s) if origin == "c" && ours(c, name) => s.to_string(),
        _ => name.to_string(),
    }
}
fn ours(c: &Connection, index: &str) -> bool {
    let sql: Option<String> = c.query_row("SELECT sql FROM main.sqlite_master WHERE type = 'index' AND name = ?1", [index], |r| r.get(0)).ok();
    sql.is_some_and(|s| s.contains(&format!("INDEX \"{index}\" ON")))
}

/// The functions and the views. Before the limit on attached databases is set.
pub fn install(c: &Connection) -> rusqlite::Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC | FunctionFlags::SQLITE_INNOCUOUS;
    c.create_scalar_function("database", 0, flags, |_| Ok(NAME))?;
    c.create_scalar_function("version", 0, flags, |_| Ok(VERSION))?;
    c.create_scalar_function("vimp_type", 2, flags, |ctx| Ok(type_part(&ctx.get::<String>(0)?, &ctx.get::<String>(1)?)))?;
    c.create_scalar_function("vimp_default", 1, flags, |ctx| Ok(ctx.get::<Option<String>>(0)?.and_then(|s| default_value(&s))))?;
    let reads = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_INNOCUOUS;
    c.create_scalar_function("vimp_index_name", 3, reads, |ctx| {
        // SAFETY: the connection that runs this function; only another statement is prepared on it.
        let conn = unsafe { ctx.get_connection()? };
        Ok(index_name(&conn, &ctx.get::<String>(0)?, &ctx.get::<String>(1)?, &ctx.get::<String>(2)?))
    })?;
    c.execute_batch("ATTACH ':memory:' AS information_schema")?;
    c.execute_batch(VIEWS)
}

/// The next word or quoted name of `s` and what is after it, without the quotes.
pub(crate) fn name(s: &str) -> Option<(String, &str)> {
    let s = s.trim_start();
    let q = s.chars().next()?;
    if matches!(q, '`' | '"') {
        let end = s[1..].find(q)? + 1;
        return Some((s[1..end].to_string(), &s[end + 1..]));
    }
    let end = s.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).unwrap_or(s.len());
    (end > 0).then(|| (s[..end].to_string(), &s[end..]))
}

/// A table's name, past the database's when it says one (`db`.`table`).
fn table(s: &str) -> Option<(String, &str)> {
    let (first, rest) = name(s)?;
    match rest.strip_prefix('.') {
        Some(r) => name(r),
        None => Some((first, rest)),
    }
}

/// What is after `words`, when `s` starts with them.
fn after<'a>(s: &'a str, words: &[&str]) -> Option<&'a str> {
    let mut s = s.trim_start();
    for w in words {
        if !word_at(s, 0, w) {
            return None;
        }
        s = s[w.len()..].trim_start();
    }
    Some(s)
}

fn ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}
fn text(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// SHOW and DESCRIBE as a SELECT; None for anything else.
pub fn show(sql: &str) -> Option<String> {
    let list = |inner: String, field: &str, rest: &str| {
        let rest = rest.trim();
        if rest.is_empty() {
            return Some(format!("SELECT * FROM ({inner})"));
        }
        if let Some(like) = after(rest, &["LIKE"]) {
            return Some(format!("SELECT * FROM ({inner}) WHERE {} LIKE {like}", ident(field)));
        }
        after(rest, &["WHERE"]).map(|w| format!("SELECT * FROM ({inner}) WHERE {w}"))
    };
    // [FROM db]
    let past_db = |rest: &str| -> Option<String> {
        match after(rest, &["FROM"]).or_else(|| after(rest, &["IN"])) {
            Some(r) => name(r).map(|(_, r)| r.to_string()),
            None => Some(rest.to_string()),
        }
    };
    let columns = |t: &str| {
        format!(
            "SELECT COLUMN_NAME AS \"Field\", COLUMN_TYPE AS \"Type\", IS_NULLABLE AS \"Null\", COLUMN_KEY AS \"Key\", COLUMN_DEFAULT AS \"Default\", \
             EXTRA AS \"Extra\" FROM information_schema.COLUMNS WHERE TABLE_NAME = {} COLLATE NOCASE ORDER BY ORDINAL_POSITION",
            text(t)
        )
    };
    if let Some(r) = after(sql, &["DESCRIBE"]).or_else(|| after(sql, &["DESC"])) {
        let (t, rest) = table(r)?;
        return rest.trim().is_empty().then(|| columns(&t));
    }
    let r = after(sql, &["SHOW"])?;
    let r = after(r, &["FULL"]).unwrap_or(r);
    if let Some(r) = after(r, &["TABLES"]) {
        let field = format!("Tables_in_{NAME}");
        return list(format!("SELECT TABLE_NAME AS {} FROM information_schema.TABLES ORDER BY TABLE_NAME", ident(&field)), &field, &past_db(r)?);
    }
    let kind = |words: &[&str]| words.iter().find_map(|w| after(r, &[w, "FROM"]).or_else(|| after(r, &[w, "IN"])));
    if let Some(r) = kind(&["COLUMNS", "FIELDS"]) {
        let (t, rest) = table(r)?;
        return list(columns(&t), "Field", &past_db(rest)?);
    }
    if let Some(r) = kind(&["INDEX", "INDEXES", "KEYS"]) {
        let (t, rest) = table(r)?;
        let inner = format!(
            "SELECT TABLE_NAME AS \"Table\", NON_UNIQUE AS \"Non_unique\", INDEX_NAME AS \"Key_name\", SEQ_IN_INDEX AS \"Seq_in_index\", \
             COLUMN_NAME AS \"Column_name\", COLLATION AS \"Collation\", CARDINALITY AS \"Cardinality\", SUB_PART AS \"Sub_part\", PACKED AS \"Packed\", \
             NULLABLE AS \"Null\", INDEX_TYPE AS \"Index_type\" FROM information_schema.STATISTICS WHERE TABLE_NAME = {} COLLATE NOCASE \
             ORDER BY INDEX_NAME <> 'PRIMARY', INDEX_NAME, SEQ_IN_INDEX",
            text(&t)
        );
        return list(inner, "Key_name", &past_db(rest)?);
    }
    None
}

/// One change of MySQL's ALTER TABLE.
#[derive(Debug, PartialEq)]
pub enum Change {
    /// SQLite has it.
    Sql(String),
    /// MODIFY: the column of that name is declared so.
    Column { table: String, name: String, def: String, auto: bool },
    DropIndex { table: String, index: String },
    /// ADD PRIMARY KEY, ADD CONSTRAINT: a line more in the table's declaration.
    Line { table: String, line: String },
}

/// `INSERT INTO t SET a = 1, b = 2 ...` as INSERT INTO t (a, b) VALUES (1, 2) ...; None: it is not one.
pub fn insert_set(sql: &str) -> Option<String> {
    let verb = ["INSERT", "REPLACE"].iter().find_map(|w| after(sql, &[w]))?;
    let r = after(verb, &["OR", "IGNORE"]).unwrap_or(verb);
    let r = after(r, &["INTO"]).unwrap_or(r);
    let (_, r) = table(r)?;
    let head = &sql[..sql.len() - r.len()];
    let sets = after(r, &["SET"])?;
    // Up to an ON CONFLICT of its own, outside quotes and parentheses.
    let items = split_top(sets);
    let (mut names, mut values, mut tail) = (Vec::new(), Vec::new(), String::new());
    for (i, item) in items.iter().enumerate() {
        let (n, v) = name(item)?;
        let v = v.trim_start().strip_prefix('=')?;
        let end = outside(v).find(|&k| word_at(v, k, "ON") && after(&v[k..], &["ON", "CONFLICT"]).is_some());
        names.push(ident(&n));
        values.push(v[..end.unwrap_or(v.len())].trim().to_string());
        if let Some(k) = end {
            tail = format!(" {}", std::iter::once(v[k..].to_string()).chain(items[i + 1..].iter().cloned()).collect::<Vec<_>>().join(","));
            break;
        }
    }
    Some(format!("{} ({}) VALUES ({}){tail}", head.trim_end(), names.join(", "), values.join(", ")))
}

/// The places of `s` outside quotes and parentheses.
fn outside(s: &str) -> impl Iterator<Item = usize> + '_ {
    let (mut quote, mut depth) = (None, 0);
    s.char_indices().filter_map(move |(i, c)| {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                }
                return None;
            }
            None => match c {
                '\'' | '"' | '`' => quote = Some(c),
                '(' => depth += 1,
                ')' => depth -= 1,
                _ => {}
            },
        }
        (quote.is_none() && depth == 0).then_some(i)
    })
}

/// The changes of an ALTER TABLE (or DROP INDEX ... ON) that SQLite does not do as it is written; None: it does.
pub fn alter(sql: &str) -> Option<Vec<Change>> {
    if let Some(r) = after(sql, &["DROP", "INDEX"]) {
        let (index, r) = name(after(r, &["IF", "EXISTS"]).unwrap_or(r))?;
        let (table, _) = table(after(r, &["ON"])?)?;
        return Some(vec![Change::DropIndex { table, index }]);
    }
    let (t, rest) = table(after(sql, &["ALTER", "TABLE"])?)?;
    let mut out = Vec::new();
    for item in split_top(rest).iter().map(|i| i.trim()).filter(|i| !i.is_empty()) {
        change(&t, item, &mut out);
    }
    let same = matches!(out.as_slice(), [Change::Sql(s)] if s.split_whitespace().eq(sql.split_whitespace()));
    (!same && !out.is_empty()).then_some(out)
}

fn change(t: &str, item: &str, out: &mut Vec<Change>) {
    let on = ident(t);
    if let Some(r) = after(item, &["ADD"]) {
        let unique = after(r, &["UNIQUE"]);
        let k = unique.unwrap_or(r);
        let k = ["FULLTEXT", "SPATIAL"].iter().find_map(|w| after(k, &[w])).unwrap_or(k);
        let key = after(k, &["KEY"]).or_else(|| after(k, &["INDEX"]));
        if let Some(k) = key.or(unique) {
            let k = after(k, &["IF", "NOT", "EXISTS"]).unwrap_or(k);
            if let Some(open) = k.find('(') {
                if let Some(close) = matching(k, open) {
                    let cols = strip_prefix_lengths(&k[open..=close]);
                    let called = name(&k[..open]).map(|n| n.0).unwrap_or_else(|| cols.chars().filter(|c| c.is_alphanumeric() || *c == '_').collect());
                    let u = if unique.is_some() { "UNIQUE " } else { "" };
                    out.push(Change::Sql(format!("CREATE {u}INDEX {} ON {on} {cols}", ident(&format!("{t}_{called}")))));
                    return;
                }
            }
        }
        if ["CONSTRAINT", "PRIMARY", "FOREIGN"].iter().any(|w| word_at(r, 0, w)) {
            out.push(Change::Line { table: t.into(), line: strip_prefix_lengths(r) });
            return;
        }
        let is_column = after(r, &["COLUMN"]);
        if is_column.is_some() || !word_at(r, 0, "CHECK") {
            let def = is_column.unwrap_or(r);
            if !def.starts_with('(') {
                out.push(Change::Sql(format!("ALTER TABLE {on} ADD COLUMN {}", with_default(&column(&placed(def))))));
                return;
            }
        }
    }
    if let Some(r) = after(item, &["MODIFY"]) {
        let auto = find_word(r, "AUTO_INCREMENT", 0).is_some();
        let def = column(&placed(after(r, &["COLUMN"]).unwrap_or(r)));
        if let Some((n, _)) = name(&def) {
            out.push(Change::Column { table: t.into(), name: n, def: as_text(&def), auto });
            return;
        }
    }
    if let Some(r) = after(item, &["CHANGE"]) {
        if let Some((old, def)) = name(after(r, &["COLUMN"]).unwrap_or(r)) {
            let auto = find_word(def, "AUTO_INCREMENT", 0).is_some();
            let def = column(&placed(def));
            if let Some((new, _)) = name(&def) {
                if old != new {
                    out.push(Change::Sql(format!("ALTER TABLE {on} RENAME COLUMN {} TO {}", ident(&old), ident(&new))));
                }
                out.push(Change::Column { table: t.into(), name: new, def: as_text(&def), auto });
                return;
            }
        }
    }
    if let Some(r) = after(item, &["DROP"]) {
        if let Some((index, _)) = after(r, &["INDEX"]).or_else(|| after(r, &["KEY"])).and_then(name) {
            out.push(Change::DropIndex { table: t.into(), index });
            return;
        }
    }
    out.push(Change::Sql(format!("ALTER TABLE {on} {item}")));
}

/// Without its place among the others (AFTER x, FIRST): a new column is the last here.
fn placed(def: &str) -> String {
    let d = def.trim();
    if let Some(i) = (0..d.len()).rev().find(|&i| d.is_char_boundary(i) && word_at(d, i, "AFTER")) {
        if name(&d[i + 5..]).is_some_and(|(_, r)| r.trim().is_empty()) {
            return d[..i].trim_end().to_string();
        }
    }
    match d.len().checked_sub(5).filter(|&i| d.is_char_boundary(i) && word_at(d, i, "FIRST")) {
        Some(i) if i > 0 => d[..i].trim_end().to_string(),
        _ => d.to_string(),
    }
}

/// A column added NOT NULL with no DEFAULT: the rows there are get MySQL's own, 0 or an empty text. SQLite wants it said.
fn with_default(def: &str) -> String {
    let Some((_, rest)) = name(def) else { return def.to_string() };
    let not_null = find_word(rest, "NOT", 0).is_some_and(|i| after(&rest[i..], &["NOT", "NULL"]).is_some());
    if !not_null || find_word(rest, "DEFAULT", 0).is_some() {
        return def.to_string();
    }
    let (ty, _) = type_of(rest);
    let zero = matches!(ty.as_str(), "tinyint" | "smallint" | "mediumint" | "int" | "bigint" | "float" | "double" | "decimal");
    format!("{def} DEFAULT {}", if zero { "0" } else { "''" })
}

/// DEFAULT X'6869' of a column of text is its text: here it would stay a blob.
fn as_text(def: &str) -> String {
    let Some((_, rest)) = name(def) else { return def.to_string() };
    if !is_text(&type_of(rest).0) {
        return def.to_string();
    }
    let Some(i) = find_word(def, "DEFAULT", 0) else { return def.to_string() };
    let v = def[i + 7..].trim_start();
    let at = def.len() - v.len();
    let Some(hex) = v.strip_prefix(['X', 'x']).and_then(|v| v.strip_prefix('\'')).and_then(|v| v.split('\'').next()) else { return def.to_string() };
    let bytes: Option<Vec<u8>> = (0..hex.len()).step_by(2).map(|k| hex.get(k..k + 2).and_then(|b| u8::from_str_radix(b, 16).ok())).collect();
    match bytes.and_then(|b| String::from_utf8(b).ok()) {
        Some(s) => format!("{}{}{}", &def[..at], text(&s), &def[at + hex.len() + 3..]),
        None => def.to_string(),
    }
}

/// Runs a change that is not one statement of SQLite's.
pub fn apply(c: &Connection, ch: &Change) -> Result<(), String> {
    match ch {
        Change::Sql(s) => c.execute_batch(s).map_err(|e| e.to_string()),
        Change::DropIndex { table, index } => {
            let names: Vec<String> = [format!("{table}_{index}"), index.clone()]
                .into_iter()
                .filter(|n| {
                    c.query_row("SELECT 1 FROM main.sqlite_master WHERE type = 'index' AND name = ?1 COLLATE NOCASE AND tbl_name = ?2 COLLATE NOCASE", [n, table], |_| Ok(()))
                        .is_ok()
                })
                .collect();
            let n = names.first().ok_or_else(|| format!("no such index: {index} on {table}"))?;
            c.execute_batch(&format!("DROP INDEX main.{}", ident(n))).map_err(|e| e.to_string())
        }
        Change::Column { table, name, def, auto } => remake(c, table, |items| {
            let mut items = with_column(items, name, def).ok_or_else(|| format!("no such column: {table}.{name}"))?;
            if *auto {
                counts_up(&mut items, name);
            }
            Ok(items)
        }),
        Change::Line { table, line } => remake(c, table, |mut items| {
            if word_at(line, 0, "PRIMARY") && items.iter().any(|i| find_word(&bare(i), "PRIMARY", 0).is_some()) {
                return Err(format!("{table} has a primary key already"));
            }
            items.push(line.clone());
            Ok(items)
        }),
    }
}

/// What is outside quotes in a line of a declaration.
fn bare(item: &str) -> String {
    outside(item).filter_map(|i| item[i..].chars().next()).collect()
}

/// Column `col` of a table's declaration is AUTO_INCREMENT. Only SQLite's INTEGER PRIMARY KEY counts up by itself, while
/// MySQL lets any column that has a key: such a one becomes the primary key, and what was it stays UNIQUE.
pub(crate) fn counts_up(items: &mut [String], col: &str) {
    let its = |i: &str| name(i).is_some_and(|(n, _)| n.eq_ignore_ascii_case(col));
    let primary = |i: &str| find_word(&bare(i), "PRIMARY", 0).is_some();
    let of_table = |i: &str| word_at(i.trim_start(), 0, "PRIMARY");
    let done = items.iter().any(|i| {
        if of_table(i) {
            let inside = i.find('(').and_then(|a| matching(i, a).map(|b| &i[a + 1..b]));
            inside.is_some_and(|x| split_top(x).len() == 1 && its(x))
        } else {
            its(i) && primary(i)
        }
    });
    if done {
        return;
    }
    for i in items.iter_mut() {
        if of_table(i) {
            if let Some(a) = i.find('(') {
                *i = format!("UNIQUE {}", &i[a..]);
            }
        } else if its(i) {
            i.push_str(" PRIMARY KEY");
        } else if primary(i) {
            let at = outside(i).find(|&k| word_at(i, k, "PRIMARY") && after(&i[k..], &["PRIMARY", "KEY"]).is_some());
            if let Some(k) = at {
                let rest = after(&i[k..], &["PRIMARY", "KEY"]).unwrap_or("").to_string();
                *i = format!("{}UNIQUE {rest}", &i[..k]);
            }
        }
    }
}

fn with_column(items: Vec<String>, col: &str, def: &str) -> Option<Vec<String>> {
    let mut found = false;
    let items = items
        .into_iter()
        .map(|item| {
            let quoted = item.trim_start().starts_with(['`', '"']);
            let key = !quoted && ["PRIMARY", "UNIQUE", "CONSTRAINT", "FOREIGN", "CHECK"].iter().any(|w| word_at(item.trim_start(), 0, w));
            if key || found || !name(&item).is_some_and(|(n, _)| n.eq_ignore_ascii_case(col)) {
                return item;
            }
            found = true;
            // MODIFY keeps the keys of the column.
            let (was, mut def) = (bare(&item), def.to_string());
            for k in ["PRIMARY", "UNIQUE"] {
                if find_word(&was, k, 0).is_some() && find_word(&bare(&def), k, 0).is_none() {
                    def.push_str(if k == "PRIMARY" { " PRIMARY KEY" } else { " UNIQUE" });
                }
            }
            def
        })
        .collect();
    found.then_some(items)
}

/// The table made anew with the lines of its declaration changed, as sqlite.org/lang_altertable.html tells it.
fn remake(c: &Connection, table: &str, lines: impl FnOnce(Vec<String>) -> Result<Vec<String>, String>) -> Result<(), String> {
    let e = |e: rusqlite::Error| e.to_string();
    if !c.is_autocommit() {
        return Err(format!("ALTER TABLE {table}: this change cannot be made inside a transaction"));
    }
    let (table, sql): (String, String) = c
        .query_row("SELECT name, sql FROM main.sqlite_master WHERE type = 'table' AND name = ?1 COLLATE NOCASE", [table], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(|_| format!("no such table: {table}"))?;
    let open = sql.find('(').ok_or("its CREATE TABLE cannot be read")?;
    let close = matching(&sql, open).ok_or("its CREATE TABLE cannot be read")?;
    let items = lines(split_top(&sql[open + 1..close]))?;
    let new = format!("vimp_new_{table}");
    let mut st = c.prepare("SELECT sql FROM main.sqlite_master WHERE tbl_name = ?1 AND type IN ('index', 'trigger') AND sql IS NOT NULL").map_err(e)?;
    let others: Vec<String> = st.query_map([&table], |r| r.get(0)).map_err(e)?.collect::<Result<_, _>>().map_err(e)?;
    drop(st);
    let mut st = c.prepare("SELECT name FROM pragma_table_xinfo(?1, 'main') WHERE hidden = 0").map_err(e)?;
    let cols: Vec<String> = st.query_map([&table], |r| r.get::<_, String>(0)).map_err(e)?.map(|n| n.map(|n| ident(&n))).collect::<Result<_, _>>().map_err(e)?;
    drop(st);
    let cols = cols.join(", ");
    let mut run = format!(
        "BEGIN; CREATE TABLE main.{n} ({}){}; INSERT INTO main.{n} ({cols}) SELECT {cols} FROM main.{t}; DROP TABLE main.{t}; ALTER TABLE main.{n} RENAME TO {t};",
        items.join(","),
        &sql[close + 1..],
        n = ident(&new),
        t = ident(&table)
    );
    for s in others {
        run.push_str(&s);
        run.push(';');
    }
    run.push_str("COMMIT;");
    // Dropping the old table must not take the rows that point at it, nor renaming the new one change what they point at.
    let keys: bool = c.pragma_query_value(None, "foreign_keys", |r| r.get(0)).map_err(e)?;
    c.execute_batch("PRAGMA foreign_keys = OFF; PRAGMA legacy_alter_table = ON").map_err(e)?;
    let done = c.execute_batch(&run).map_err(e);
    if done.is_err() && !c.is_autocommit() {
        let _ = c.execute_batch("ROLLBACK");
    }
    c.execute_batch(&format!("PRAGMA legacy_alter_table = OFF; PRAGMA foreign_keys = {}", keys as u8)).map_err(e)?;
    done
}

#[cfg(test)]
mod tests {
    use crate::db::{Cell, Db, Outcome, Params};
    use rusqlite::types::Value;

    fn rows(db: &Db, sql: &str, p: &[&str]) -> Vec<Vec<String>> {
        let p = Params { list: p.iter().map(|s| Value::Text(s.to_string())).collect(), ..Default::default() };
        match db.query(sql, &p).unwrap_or_else(|e| panic!("{e}\n{sql}")) {
            Outcome::Rows(r) => r
                .into_iter()
                .map(|r| {
                    r.into_iter()
                        .map(|(_, c)| match c {
                            Cell::Null => "-".into(),
                            Cell::Bool(b) => b.to_string(),
                            Cell::Int(i) => i.to_string(),
                            Cell::Real(f) => f.to_string(),
                            Cell::Text(t) => String::from_utf8(t).unwrap(),
                        })
                        .collect()
                })
                .collect(),
            o => panic!("{o:?}"),
        }
    }
    fn flat(db: &Db, sql: &str, p: &[&str]) -> String {
        rows(db, sql, p).iter().map(|r| r.join(" ")).collect::<Vec<_>>().join("; ")
    }
    fn run(db: &Db, sql: &str) {
        db.query(sql, &Params::default()).unwrap_or_else(|e| panic!("{e}\n{sql}"));
    }
    fn users() -> Db {
        let db = Db::open(None).unwrap();
        run(
            &db,
            "CREATE TABLE `users` (`identifier` VARCHAR(60) NOT NULL, `ssn` VARCHAR(11) NULL DEFAULT NULL, `group` varchar(50) DEFAULT 'user',
             `cash` INT(11) unsigned NOT NULL DEFAULT 0, `about` LONGTEXT, PRIMARY KEY (`identifier`), KEY `by_group` (`group`(10))) ENGINE=InnoDB;
             CREATE TABLE cars (id INT NOT NULL AUTO_INCREMENT, owner VARCHAR(60), km DECIMAL(10,2) NOT NULL DEFAULT 0.00, PRIMARY KEY (id),
             UNIQUE KEY o (owner), FOREIGN KEY (owner) REFERENCES users (identifier) ON DELETE CASCADE)",
        );
        run(&db, "INSERT INTO users (identifier, `group`) VALUES ('a', 'admin'), ('b', 'user')");
        run(&db, "INSERT INTO cars (owner) VALUES ('a'), ('b')");
        db
    }

    #[test]
    fn information_schema_tells_what_mysql_would() {
        let db = users();
        let count = "SELECT COUNT(*) FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ?";
        assert_eq!((flat(&db, count, &["users"]), flat(&db, count, &["nope"]), flat(&db, count, &["vimp_kvp"])), ("1".into(), "0".into(), "0".into()));
        assert_eq!(flat(&db, "SELECT TABLE_NAME, ENGINE FROM INFORMATION_SCHEMA.TABLES ORDER BY 1", &[]), "cars InnoDB; users InnoDB");
        let q = "SELECT COLUMN_NAME, DATA_TYPE, CHARACTER_MAXIMUM_LENGTH, NUMERIC_PRECISION, NUMERIC_SCALE, IS_NULLABLE, COLUMN_DEFAULT, COLUMN_KEY, EXTRA
                 FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ? ORDER BY ORDINAL_POSITION";
        assert_eq!(
            flat(&db, q, &["users"]),
            "identifier varchar 60 - - NO - PRI ; ssn varchar 11 - - YES -  ; group varchar 50 - - YES user MUL ; cash int - 10 0 NO 0  ; about longtext 4294967295 - - YES -  "
        );
        assert_eq!(flat(&db, q, &["cars"]), "id int - 10 0 NO - PRI auto_increment; owner varchar 60 - - YES - UNI ; km decimal - 10 2 NO 0.00  ");
        let s = "SELECT INDEX_NAME, NON_UNIQUE, SEQ_IN_INDEX, COLUMN_NAME FROM information_schema.STATISTICS WHERE TABLE_NAME = ? ORDER BY 2, 1";
        assert_eq!(flat(&db, s, &["users"]), "PRIMARY 0 1 identifier; by_group 1 1 group");
        assert_eq!(flat(&db, s, &["cars"]), "PRIMARY 0 1 id; sqlite_autoindex_cars_1 0 1 owner");
        assert!(db.query("SELECT * FROM information_schema.TABLES; ATTACH 'x.db' AS y", &Params::default()).is_err(), "still no other file");
    }

    #[test]
    fn show_and_describe() {
        let db = users();
        assert_eq!(flat(&db, "SHOW TABLES", &[]), "cars; users");
        assert_eq!(flat(&db, "SHOW TABLES LIKE 'us%'", &[]), "users");
        assert_eq!(flat(&db, "SHOW COLUMNS FROM `users` LIKE 'c%'", &[]), "cash int(11) NO  0 ");
        assert_eq!(rows(&db, "show full columns from users", &[]), rows(&db, "DESCRIBE users", &[]));
        assert_eq!(rows(&db, "SHOW COLUMNS FROM users WHERE Field = ?", &["ssn"]).len(), 1);
        assert_eq!(rows(&db, "SHOW INDEX FROM users WHERE Key_name = ?", &["by_group"]).len(), 1);
        assert!(rows(&db, "SHOW COLUMNS FROM nope", &[]).is_empty());
    }

    #[test]
    fn a_table_is_altered_as_in_mysql() {
        let db = users();
        run(&db, "CREATE TRIGGER t AFTER UPDATE ON users BEGIN UPDATE cars SET km = km + 1 WHERE owner = NEW.identifier; END");
        let col = |n: &str| flat(&db, "SELECT COLUMN_TYPE, IS_NULLABLE, COLUMN_DEFAULT FROM information_schema.COLUMNS WHERE TABLE_NAME = 'users' AND COLUMN_NAME = ?", &[n]);
        run(&db, "ALTER TABLE `users` ADD COLUMN `job` VARCHAR(50) NOT NULL DEFAULT 'none' AFTER `ssn`, ADD level INT NOT NULL, ADD UNIQUE KEY `uq` (`ssn`), ADD INDEX (`job`)");
        assert_eq!((col("job"), col("level")), ("varchar(50) NO none".into(), "int NO 0".into()));
        run(&db, "ALTER TABLE users MODIFY COLUMN `group` VARCHAR(80) CHARACTER SET utf8mb4 COLLATE utf8mb4_general_ci NOT NULL DEFAULT X'757365722773'");
        assert_eq!(col("group"), "varchar(80) NO user's");
        run(&db, "ALTER TABLE users CHANGE `about` `bio` TEXT NULL, MODIFY identifier VARCHAR(90) NOT NULL FIRST");
        assert_eq!((col("bio"), col("identifier"), col("about")), ("text YES -".into(), "varchar(90) NO -".into(), "".into()));
        // The rows, what points at them, the indexes and the trigger are as they were.
        assert_eq!(flat(&db, "SELECT identifier, `group`, job FROM users ORDER BY 1", &[]), "a admin none; b user none");
        assert_eq!(flat(&db, "SELECT owner FROM cars ORDER BY 1", &[]), "a; b");
        assert_eq!(flat(&db, "SELECT DISTINCT INDEX_NAME FROM information_schema.STATISTICS WHERE TABLE_NAME = 'users' ORDER BY 1", &[]), "PRIMARY; by_group; job; uq");
        run(&db, "UPDATE users SET ssn = '1' WHERE identifier = 'a'");
        assert_eq!(flat(&db, "SELECT km FROM cars ORDER BY owner", &[]), "1; 0");
        assert!(db.query("UPDATE users SET ssn = '1'", &Params::default()).is_err(), "one ssn each");
        run(&db, "DELETE FROM users WHERE identifier = 'b'");
        assert_eq!(flat(&db, "SELECT owner FROM cars", &[]), "a", "its car goes with it");
        run(&db, "ALTER TABLE users DROP INDEX by_group; DROP INDEX uq ON users");
        assert_eq!(flat(&db, "SELECT DISTINCT INDEX_NAME FROM information_schema.STATISTICS WHERE TABLE_NAME = 'users' ORDER BY 1", &[]), "PRIMARY; job");
        run(&db, "ALTER TABLE cars MODIFY id INT NOT NULL AUTO_INCREMENT");
        run(&db, "INSERT INTO cars (km) VALUES (5)");
        assert_eq!(flat(&db, "SELECT COUNT(*) FROM cars WHERE id IS NULL", &[]), "0", "it still counts up by itself");
    }

    #[test]
    fn a_phpmyadmin_export_and_insert_set() {
        let db = Db::open(None).unwrap();
        run(
            &db,
            "SET SQL_MODE = 'NO_AUTO_VALUE_ON_ZERO'; START TRANSACTION;
             CREATE TABLE `jobs` (`name` varchar(50) NOT NULL, `label` varchar(50) DEFAULT 'a, (b') ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;
             CREATE TABLE `grades` (`id` int(11) NOT NULL, `job` varchar(50) DEFAULT NULL) ENGINE=InnoDB;
             INSERT INTO `jobs` (`name`, `label`) VALUES ('police', 'PRIMARY'); INSERT INTO `grades` (`id`, `job`) VALUES (4, 'police'); COMMIT;
             ALTER TABLE `jobs` ADD PRIMARY KEY (`name`);
             ALTER TABLE `grades` ADD PRIMARY KEY (`id`), ADD KEY `job` (`job`);
             ALTER TABLE `grades` MODIFY `id` int(11) NOT NULL AUTO_INCREMENT, AUTO_INCREMENT=5;
             ALTER TABLE `grades` ADD CONSTRAINT `fk` FOREIGN KEY (`job`) REFERENCES `jobs` (`name`) ON DELETE CASCADE",
        );
        run(&db, "INSERT INTO `grades` SET `job` = 'police'");
        assert_eq!(flat(&db, "SELECT id, job FROM grades ORDER BY id", &[]), "4 police; 5 police");
        assert_eq!(flat(&db, "SELECT DISTINCT INDEX_NAME FROM information_schema.STATISTICS WHERE TABLE_NAME = 'grades' ORDER BY 1", &[]), "PRIMARY; job");
        assert!(db.query("ALTER TABLE jobs ADD PRIMARY KEY (label)", &Params::default()).unwrap_err().contains("already"));
        for label in ["x, SET y = 1", "z"] {
            let p = Params { list: vec![Value::Text(label.into())], ..Default::default() };
            db.query("INSERT INTO `jobs` SET `name` = CONCAT('a', 'mb'), `label` = ? ON DUPLICATE KEY UPDATE `label` = VALUES(`label`), `name` = 'amb'", &p).unwrap();
        }
        run(&db, "INSERT IGNORE INTO jobs SET name = 'amb', label = 'q ON CONFLICT'; REPLACE INTO jobs SET name = 'taxi', label = NULL");
        assert_eq!(flat(&db, "SELECT name, label FROM jobs ORDER BY name", &[]), "amb z; police PRIMARY; taxi -");
        run(&db, "DELETE FROM jobs WHERE name = 'police'");
        assert_eq!(flat(&db, "SELECT COUNT(*) FROM grades", &[]), "0");
    }

    #[test]
    fn a_column_that_counts_up_and_is_not_the_primary_key() {
        for sql in [
            "CREATE TABLE u (`identifier` VARCHAR(60) NOT NULL, `id` INT NOT NULL AUTO_INCREMENT, PRIMARY KEY (`identifier`), UNIQUE KEY `id` (`id`))",
            "CREATE TABLE u (`identifier` VARCHAR(60) NOT NULL PRIMARY KEY, `id` INT NOT NULL AUTO_INCREMENT, UNIQUE KEY `id` (`id`))",
            "CREATE TABLE u (`identifier` VARCHAR(60) NOT NULL, `id` INT NOT NULL); ALTER TABLE u ADD PRIMARY KEY (`identifier`), ADD UNIQUE KEY `id` (`id`);
             ALTER TABLE u MODIFY `id` INT NOT NULL AUTO_INCREMENT",
        ] {
            let db = Db::open(None).unwrap();
            run(&db, sql);
            run(&db, "INSERT INTO u (identifier) VALUES ('a'), ('b')");
            assert_eq!(flat(&db, "SELECT id, identifier FROM u ORDER BY id", &[]), "1 a; 2 b", "{sql}");
            assert!(db.query("INSERT INTO u (identifier) VALUES ('a')", &Params::default()).is_err(), "{sql}");
            run(&db, "INSERT INTO u (identifier) VALUES ('a') ON DUPLICATE KEY UPDATE identifier = 'c'");
            assert_eq!(flat(&db, "SELECT id FROM u WHERE identifier = 'c'", &[]), "1", "{sql}");
        }
    }

    #[test]
    fn a_change_that_cannot_be_made_changes_nothing() {
        let db = users();
        let p = Params::default();
        assert!(db.query("ALTER TABLE users MODIFY ssn VARCHAR(11) NOT NULL", &p).unwrap_err().contains("NOT NULL"), "there are rows without one");
        assert_eq!(flat(&db, "SELECT COUNT(*) FROM users", &[]), "2");
        assert_eq!(flat(&db, "SHOW TABLES", &[]), "cars; users");
        assert!(db.query("ALTER TABLE users MODIFY nope INT", &p).is_err() && db.query("ALTER TABLE users DROP INDEX nope", &p).is_err());
        for bad in ["ALTER TABLE vimp_kvp MODIFY value TEXT", "ALTER TABLE `vimp_kvp` ADD KEY x (value)", "SELECT * FROM information_schema.TABLES, vimp_kvp"] {
            assert!(db.query(bad, &p).unwrap_err().contains("VI:MP refuses"), "{bad}");
        }
        assert!(db.transaction(&[("ALTER TABLE users MODIFY cash BIGINT".into(), p.clone())]).is_err());
        run(&db, "DELETE FROM users WHERE identifier = 'a'");
        assert_eq!(flat(&db, "SELECT owner FROM cars", &[]), "b", "foreign keys are on again");
    }
}
