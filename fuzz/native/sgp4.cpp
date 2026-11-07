#include "earth_sgp4.h"

#include <cassert>
#include <cmath>
#include <cstddef>
#include <cstdint>
#include <cstring>
#include <memory>
#include <string>

extern "C" int LLVMFuzzerTestOneInput(const uint8_t *data, size_t size)
{
    // A local TLE text triple followed by little-endian i64 seconds/i32 usec.
    // All strings are owned and NUL terminated before crossing the C ABI.
    const std::string input(reinterpret_cast<const char *>(data), size);
    const auto a = input.find('\n');
    if (a == std::string::npos) return 0;
    const auto b = input.find('\n', a + 1);
    if (b == std::string::npos) return 0;
    const auto c = input.find('\n', b + 1);
    if (c == std::string::npos) return 0;
    const auto name = input.substr(0, a);
    const auto one = input.substr(a + 1, b - a - 1);
    const auto two = input.substr(b + 1, c - b - 1);
    int64_t seconds = 1783850000;
    int32_t micros = 0;
    if (size - c - 1 >= 12) {
        std::memcpy(&seconds, data + c + 1, 8);
        std::memcpy(&micros, data + c + 9, 4);
    }
    using Handle = std::unique_ptr<earth_sgp4_t, decltype(&earth_sgp4_destroy)>;
    Handle handle(earth_sgp4_create(), earth_sgp4_destroy);
    assert(handle);
    double lat = 123.0, lon = 123.0, alt = 123.0;
    assert(earth_sgp4_propagate_unix_utc(handle.get(), seconds, micros, &lat, &lon, &alt)
           == EARTH_SGP4_ERROR_NOT_LOADED);
    const int status = earth_sgp4_load_tle(handle.get(), name.c_str(), one.c_str(), two.c_str());
    if (status != EARTH_SGP4_SUCCESS) {
        assert(earth_sgp4_last_error(handle.get())[0] != '\0');
        return 0;
    }
    const int propagated = earth_sgp4_propagate_unix_utc(handle.get(), seconds, micros, &lat, &lon, &alt);
    if (propagated == EARTH_SGP4_SUCCESS) {
        assert(std::isfinite(lat) && std::isfinite(lon) && std::isfinite(alt));
    } else {
        assert(lat == 123.0 && lon == 123.0 && alt == 123.0);
    }
    // A rejected replacement must preserve the last successfully loaded orbit.
    assert(earth_sgp4_load_tle(handle.get(), nullptr, "", "") != EARTH_SGP4_SUCCESS);
    double lat2 = 123.0, lon2 = 123.0, alt2 = 123.0;
    assert(earth_sgp4_propagate_unix_utc(handle.get(), seconds, micros, &lat2, &lon2, &alt2)
           == propagated);
    if (propagated == EARTH_SGP4_SUCCESS) {
        assert(lat == lat2 && lon == lon2 && alt == alt2);
    }
    return 0;
}
