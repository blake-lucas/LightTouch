// The device's position (Settings > Location): one for the whole app, not per device. The runtime holds it and writes
// it to the GPS receiver of a modem that has one (the iPhone 3GS's and iPhone 5's, qemu-ios ios_baseband_gps.c) once the
// engine is ready, whenever it changes and after a save state loads (the state carries the position it was saved
// with). The fix string follows the modem's gps-fix rules (ios_bb_gps_set), so a value made here is one it takes.
#pragma once
#include "lighttouch.h"
#include <cmath>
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
    const double altitude = l.has_altitude && std::isfinite(l.altitude) ? std::fmax(-100000, std::fmin(100000, l.altitude)) : 0;
    const double speed = std::isfinite(l.speed) && l.speed > 0 ? std::fmin(1000, l.speed) : 0;
    double course = -1;
    if (std::isfinite(l.course) && l.course >= 0) {
        course = std::fmod(l.course, 360.0);
        if (course >= 359.95)  // would print as 360.0
            course = 0;
    }
    const double accuracy = std::isfinite(l.accuracy) && l.accuracy > 0 ? std::fmax(1, std::fmin(100000, l.accuracy)) : 5;
    char out[160];
    snprintf(out, sizeof out, "%.7f,%.7f,%.1f,%.2f,%.1f,%.1f", l.latitude, l.longitude, altitude, speed, course, accuracy);
    return out;
}

} // namespace lt::location
