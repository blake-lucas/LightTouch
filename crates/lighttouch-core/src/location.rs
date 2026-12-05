//! The device's position (Settings → Location): one for the whole app, not a device's. Every running device whose
//! modem has a GPS receiver (the iPhone 3GS's and iPhone 5's) reports it to iOS (`Runtime::set_location`); the core
//! keeps the receiver's rules (`lt_runtime_set_location`).
use lighttouch_sys as sys;
use serde::{Deserialize, Serialize};

/// A position in degrees (WGS84).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Location {
    pub latitude: f64,
    pub longitude: f64,
}

impl Location {
    /// Apple Park, Cupertino: the default.
    pub const APPLE_PARK: Location = Location { latitude: 37.3349, longitude: -122.0090 };

    /// Within -90..90 and -180..180 degrees, which the receiver takes.
    pub fn valid(&self) -> bool {
        self.latitude.is_finite()
            && self.longitude.is_finite()
            && self.latitude.abs() <= 90.0
            && self.longitude.abs() <= 180.0
    }

    /// Parse typed coordinates ("37.3349", "-122.009"); `None` unless both are numbers in range.
    pub fn parse(latitude: &str, longitude: &str) -> Option<Location> {
        let location = Location { latitude: latitude.trim().parse().ok()?, longitude: longitude.trim().parse().ok()? };
        location.valid().then_some(location)
    }

    pub(crate) fn to_raw(self) -> sys::lt_location {
        let mut raw = sys::lt_location::new();
        unsafe { sys::lt_location_defaults(&mut raw) };
        raw.latitude = self.latitude;
        raw.longitude = self.longitude;
        raw
    }
}

impl Default for Location {
    fn default() -> Self {
        Self::APPLE_PARK
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_is_the_cores() {
        let raw = Location::default().to_raw();
        let mut core = sys::lt_location::new();
        unsafe { sys::lt_location_defaults(&mut core) };
        assert_eq!((raw.latitude, raw.longitude), (core.latitude, core.longitude));
        assert_eq!((raw.speed, raw.course, raw.has_altitude), (-1.0, -1.0, 0));
    }

    #[test]
    fn typed_coordinates_parse_in_range_only() {
        assert_eq!(Location::parse(" 51.5 ", "-0.12"), Some(Location { latitude: 51.5, longitude: -0.12 }));
        assert_eq!(Location::parse("90", "180"), Some(Location { latitude: 90.0, longitude: 180.0 }));
        assert_eq!(Location::parse("90.1", "0"), None);
        assert_eq!(Location::parse("0", "-180.5"), None);
        assert_eq!(Location::parse("north", "0"), None);
        assert_eq!(Location::parse("NaN", "0"), None);
    }
}
