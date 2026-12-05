//! The installation proxy (`com.apple.mobile.installation_proxy`): lists installed apps, installs a package
//! staged in `PublicStaging`, and removes apps. Requests and replies are lockdown-framed plists.
use crate::lockdown::Conn;
use crate::{Error, Result, string};
use plist::{Dictionary, Value};

/// One installed user app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledApp {
    pub bundle_id: String,
    pub name: Option<String>,
    pub version: Option<String>,
    pub short_version: Option<String>,
}

/// A status reply while installing.
#[derive(Debug, Clone, PartialEq)]
pub enum InstallStatus {
    Progress { status: String, percent: Option<u64> },
    Complete,
}

fn failure(reply: &Dictionary) -> Option<Error> {
    let error = string(reply, "Error")?;
    let description = string(reply, "ErrorDescription").filter(|d| !d.is_empty()).unwrap_or(error);
    Some(Error(match ios10_refusal(&description) {
        true => format!(
            "{description}{} If this iPhone 5 was prepared with an older LightTouch, prepare it again: newer ones install \
             apps like this.",
            if description.ends_with('.') { "" } else { "." }
        ),
        false => description,
    }))
}

/// installd refusals only iOS 10 makes (the iPhone 5), which its AppSync answers since guest tools serial 52: an app
/// signed by hand (its signing identifier isn't its bundle ID, or it has no application-identifier entitlement), or
/// one with a WatchKit companion. The AppSync is on the system volume, so a device prepared before keeps refusing.
fn ios10_refusal(description: &str) -> bool {
    description.contains("does not match bundle identifier")
        || description.contains("missing the application-identifier entitlement")
        || description.contains("WatchKit")
}

/// Any app on the device, system ones included (the Tools view's Apps tab).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestApp {
    pub bundle_id: String,
    pub name: String,
    pub version: Option<String>,
    /// Part of iOS (ApplicationType System): it can't be removed.
    pub system: bool,
}

/// The names iOS shows for its own apps, whose Info.plist keeps them only in localized strings.
fn system_name(bundle_id: &str) -> Option<&'static str> {
    Some(match bundle_id {
        "com.apple.Preferences" => "Settings",
        "com.apple.mobilesafari" => "Safari",
        "com.apple.mobilemail" => "Mail",
        "com.apple.mobilecal" => "Calendar",
        "com.apple.mobilenotes" => "Notes",
        "com.apple.mobiletimer" => "Clock",
        "com.apple.MobileAddressBook" => "Contacts",
        "com.apple.mobileslideshow" => "Photos",
        "com.apple.camera" => "Camera",
        "com.apple.calculator" => "Calculator",
        "com.apple.weather" => "Weather",
        "com.apple.stocks" => "Stocks",
        "com.apple.Maps" => "Maps",
        "com.apple.youtube" => "YouTube",
        "com.apple.AppStore" => "App Store",
        "com.apple.MobileStore" => "iTunes",
        "com.apple.VoiceMemos" => "Voice Memos",
        "com.apple.mobilephone" => "Phone",
        "com.apple.MobileSMS" => "Messages",
        "com.apple.mobileipod" => "Music",
        "com.apple.gamecenter" => "Game Center",
        "com.apple.reminders" => "Reminders",
        "com.apple.Passbook" => "Passbook",
        "com.apple.facetime" => "FaceTime",
        "com.apple.mobileme.fmip1" => "Find iPhone",
        "com.apple.Bridge" => "Newsstand",
        "com.apple.nike" => "Nike + iPod",
        _ => return None,
    })
}

/// The apps of one ApplicationType ("User" or "System"). iOS 3 ends the connection after a Browse, so each kind
/// takes its own.
pub fn browse_apps(conn: &mut Conn, kind: &str) -> Result<Vec<GuestApp>> {
    let system = kind == "System";
    Ok(browse(conn, kind)?
        .iter()
        .filter_map(|app| {
            let bundle_id = string(app, "CFBundleIdentifier")?;
            let name = string(app, "CFBundleDisplayName")
                .or_else(|| system_name(&bundle_id).map(str::to_string))
                .or_else(|| string(app, "CFBundleName"))
                .or_else(|| string(app, "CFBundleExecutable"))
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| bundle_id.clone());
            let version = string(app, "CFBundleShortVersionString").or_else(|| string(app, "CFBundleVersion"));
            Some(GuestApp { bundle_id, name, version, system })
        })
        .collect())
}

/// User apps first, then iOS's own, each by name.
pub fn sort_apps(apps: &mut [GuestApp]) {
    apps.sort_by(|a, b| a.system.cmp(&b.system).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
}

/// One Browse request's apps, as their Info.plist dictionaries.
fn browse(conn: &mut Conn, kind: &str) -> Result<Vec<Dictionary>> {
    conn.send(Dictionary::from_iter([
        ("Command", Value::from("Browse")),
        ("ClientOptions", Value::Dictionary(Dictionary::from_iter([("ApplicationType", Value::from(kind))]))),
    ]))?;
    let mut apps = Vec::new();
    loop {
        let reply = conn.receive()?;
        if let Some(error) = failure(&reply) {
            return Err(error);
        }
        for app in reply.get("CurrentList").and_then(|v| v.as_array()).into_iter().flatten() {
            if let Some(app) = app.as_dictionary() {
                apps.push(app.clone());
            }
        }
        match string(&reply, "Status").as_deref() {
            Some("Complete") | None => return Ok(apps),
            _ => {}
        }
    }
}

pub fn browse_user_apps(conn: &mut Conn) -> Result<Vec<InstalledApp>> {
    Ok(browse(conn, "User")?
        .iter()
        .filter_map(|app| {
            Some(InstalledApp {
                bundle_id: string(app, "CFBundleIdentifier")?,
                name: string(app, "CFBundleDisplayName").or_else(|| string(app, "CFBundleName")),
                version: string(app, "CFBundleVersion"),
                short_version: string(app, "CFBundleShortVersionString"),
            })
        })
        .collect())
}

/// Ask for `package` (a path under the AFC root) to be installed. Follow with `install_status` until complete.
pub fn submit_install(conn: &mut Conn, package: &str) -> Result<()> {
    submit_install_as(conn, package, None)
}

/// The same with a `PackageType` ("Developer": `package` is an app directory, as Xcode installs one).
pub fn submit_install_as(conn: &mut Conn, package: &str, package_type: Option<&str>) -> Result<()> {
    let mut options = Dictionary::new();
    if let Some(kind) = package_type {
        options.insert("PackageType".into(), Value::from(kind));
    }
    conn.send(Dictionary::from_iter([
        ("Command", Value::from("Install")),
        ("PackagePath", Value::from(package)),
        ("ClientOptions", Value::Dictionary(options)),
    ]))
}

pub fn install_status(conn: &mut Conn) -> Result<InstallStatus> {
    let reply = conn.receive()?;
    if let Some(error) = failure(&reply) {
        return Err(error);
    }
    Ok(match string(&reply, "Status").as_deref() {
        Some("Complete") => InstallStatus::Complete,
        status => InstallStatus::Progress {
            status: status.unwrap_or("Installing").to_string(),
            percent: reply.get("PercentComplete").and_then(|v| v.as_unsigned_integer()),
        },
    })
}

/// Remove `bundle_id` and its data. The proxy answers with progress replies until `Complete`.
pub fn uninstall(conn: &mut Conn, bundle_id: &str) -> Result<()> {
    conn.send(Dictionary::from_iter([
        ("Command", Value::from("Uninstall")),
        ("ApplicationIdentifier", Value::from(bundle_id)),
        ("ClientOptions", Value::Dictionary(Dictionary::new())),
    ]))?;
    while install_status(conn)? != InstallStatus::Complete {}
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ios10_refusals_say_an_older_iphone_5_needs_preparing_again() {
        let reply = |description: &str| {
            let mut d = Dictionary::new();
            d.insert("Error".into(), "ApplicationVerificationFailed".into());
            d.insert("ErrorDescription".into(), description.into());
            failure(&d).unwrap().0
        };
        let hand =
            reply("Code signing identifier (translator) does not match bundle identifier (com.appicfun.translator)");
        assert!(hand.starts_with("Code signing identifier") && hand.ends_with("install apps like this."), "{hand}");
        assert!(hand.contains("translator). If this iPhone 5"), "{hand}");
        assert!(reply("Application is missing the application-identifier entitlement.").contains("prepare it again"));
        assert!(
            reply("The WatchKit 1.0 app being installed contains an invalid application executable.")
                .contains("iPhone 5")
        );
        assert_eq!(reply("Failed to verify code signature"), "Failed to verify code signature");
    }

    #[test]
    fn user_apps_come_first_then_system_ones_by_name() {
        let app =
            |id: &str, name: &str, system| GuestApp { bundle_id: id.into(), name: name.into(), version: None, system };
        let mut apps =
            vec![app("a", "safari", true), app("b", "Zed", false), app("c", "Clock", true), app("d", "abc", false)];
        sort_apps(&mut apps);
        assert_eq!(apps.iter().map(|a| a.bundle_id.as_str()).collect::<Vec<_>>(), ["d", "b", "c", "a"]);
        assert_eq!(system_name("com.apple.Preferences"), Some("Settings"));
    }
}
