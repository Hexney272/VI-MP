#include "doors.h"

#include <cstring>

#include "script_cells.h"

namespace vimp::gamehost {
namespace {
std::uint64_t ask(std::uint64_t native, std::uint64_t door) {
    detail::ScriptCells call(native);
    call.push(door);
    return call.finish()[0];
}
}

std::uint64_t door_of(EntityRef object) {
    detail::ScriptCells call(0x00D31BCE46639701ull);  // GET_DOOR_FROM_ENTITY
    call.push(object.first);
    call.push(object.second);
    return call.finish()[0];
}
bool door_here(std::uint64_t door) { return (ask(0x03F702CB2068322Bull, door) & 0xFF) != 0; }    // DOOR_SYSTEM_GET_IS_PHYSICS_LOADED
bool door_locked(std::uint64_t door) { return (ask(0x3ADEA79DDF95AD81ull, door) & 0xFF) != 0; }  // IS_LOCKED_DOOR
float door_ratio(std::uint64_t door) {
    const std::uint64_t cell = ask(0x568293CB26F4DBBCull, door);  // GET_DOOR_OPEN_RATIO
    float ratio = 0;
    std::memcpy(&ratio, &cell, sizeof ratio);
    return ratio;
}
// As VimpBuildingDoor moves one (scripts.cpp), which was seen in the game (#420).
void door_move(std::uint64_t door, float ratio) {
    if (ratio == 0.0f) {
        detail::ScriptCells close(0xA1F27C0D57E673AAull);  // CLOSE_DOOR
        close.push(door);
        close.push(0);
        close.push(0);
        close.finish();
        return;
    }
    detail::ScriptCells move(0xD86113579EC79365ull);  // SET_DOOR_OPEN_RATIO
    move.push(door);
    move.push_float(ratio);
    move.push(0);
    move.push(1);
    move.finish();
}
namespace {
void request_flags(std::uint64_t door, std::uint32_t mask, std::uint32_t value) {
    detail::ScriptCells request(0x395269F19E3F424Eull);  // REQUEST_SET_DOOR_FLAGS
    request.push(door);
    request.push(0);
    request.push(mask);
    request.push(value);
    request.push(0u);
    request.finish();
}
}
void door_lock(std::uint64_t door) {
    detail::ScriptCells close(0xA1F27C0D57E673AAull);  // CLOSE_DOOR
    close.push(door);
    close.push(1);
    close.push(0);
    close.finish();
    request_flags(door, 0x00000001u, 0x00000001u);  // LOCKED (bit 0)
}
void door_unlock(std::uint64_t door) { request_flags(door, 0x00280001u, 0u); }  // LOCKED, bit 19, FORCE_LOCKED (bit 21)
void door_lock_clear(std::uint64_t door) {
    for (int scripted = 0; scripted < 2; ++scripted) {
        detail::ScriptCells clear(0xADC134C21B0AB75Dull);  // CLEAR_DOOR_FLAGS_REQUEST
        clear.push(door);
        clear.push(scripted);
        clear.finish();
    }
}

} // namespace vimp::gamehost
