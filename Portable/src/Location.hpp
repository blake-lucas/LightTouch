// The device's position (Settings > Location): one for the whole app, not per device. The runtime holds it and writes
// it to the GPS receiver of a modem that has one (the iPhone 3GS's and iPhone 5's, qemu-ios ios_baseband_gps.c) once
// the engine is ready, whenever it changes and after a save state loads (the state carries the position it was saved
// with). The fix string follows the modem's gps-fix rules (ios_bb_gps_set), so a value made here is one it takes.
#pragma once
#include "lighttouch.h"
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <string>

namespace lt::location {

// Apple Park, Cupertino: the default, as Light Touch for Mac's.
constexpr double default_latitude = 37.3349, default_longitude = -122.0090;

inline void defaults(lt_location *l) {
    l->latitude = default_latitude;
    l->longitude = default_longitude;
    l->altitude = 0;
    l->has_altitude = 0;
    l->speed = -1;
    l->course = -1;
    l->accuracy = 0;
}

inline bool ok(double latitude, double longitude) {
    return std::isfinite(latitude) && std::isfinite(longitude) && std::fabs(latitude) <= 90 &&
           std::fabs(longitude) <= 180;
}

// The modem's gps-fix for a position: "lat,lon,alt,speed,course,accuracy". The optional fields are brought inside the
// modem's ranges, since one out of range refuses the whole fix: unknown or impossible speed 0 (the receiver says
// stationary), course -1 when unknown, accuracy 5 m when unknown (a clear-sky fix), altitude within +-100 km.
inline std::string fix(const lt_location &l) {
    const double altitude =
        l.has_altitude && std::isfinite(l.altitude) ? std::fmax(-100000, std::fmin(100000, l.altitude)) : 0;
    const double speed = std::isfinite(l.speed) && l.speed > 0 ? std::fmin(1000, l.speed) : 0;
    double course = -1;
    if (std::isfinite(l.course) && l.course >= 0) {
        course = std::fmod(l.course, 360.0);
        if (course >= 359.95) // would print as 360.0
            course = 0;
    }
    const double accuracy =
        std::isfinite(l.accuracy) && l.accuracy > 0 ? std::fmax(1, std::fmin(100000, l.accuracy)) : 5;
    char out[160];
    snprintf(out, sizeof out, "%.7f,%.7f,%.1f,%.2f,%.1f,%.1f", l.latitude, l.longitude, altitude, speed, course,
             accuracy);
    return out;
}

// Boards whose position comes from Wi-Fi location (lt::network's answer to locationd), not a GPS receiver the
// emulator drives: the iPhone 4 (its BCM4750 is not modeled), the original iPhone, the iPod touches and the iPad. The
// iPhone 3GS's and iPhone 5's GPS is in their modem.
inline bool wifi_located(const std::string &board) { return board != "n88ap" && board != "n42ap"; }

// How far the position moves before a Wi-Fi-located device gets a new access point (and so asks where it is again).
constexpr double wifi_step = 100; // meters

// Meters between two positions (haversine).
inline double distance(double lat1, double lon1, double lat2, double lon2) {
    const double r = 6371000, rad = 3.14159265358979323846 / 180;
    const double a = std::pow(std::sin((lat2 - lat1) * rad / 2), 2) +
                     std::cos(lat1 * rad) * std::cos(lat2 * rad) * std::pow(std::sin((lon2 - lon1) * rad / 2), 2);
    return 2 * r * std::asin(std::sqrt(std::fmin(1, a)));
}

// The access point for a position: a locally administered address in the model's own 02:00:5e range, from a hash of
// the position to about a meter, so a position iOS has seen before gets the access point it placed there.
inline std::string bssid(const lt_location &l) {
    uint64_t h = 1469598103934665603ull; // FNV-1a
    for (const int64_t v : {int64_t(std::llround(l.latitude * 1e5)), int64_t(std::llround(l.longitude * 1e5))})
        for (int i = 0; i < 8; i++) {
            h ^= uint64_t(v) >> (8 * i) & 0xff;
            h *= 1099511628211ull;
        }
    char out[18];
    snprintf(out, sizeof out, "02:00:5e:%02x:%02x:%02x", unsigned(h >> 16 & 0xff), unsigned(h >> 8 & 0xff),
             unsigned(h & 0xff));
    return out;
}

} // namespace lt::location
