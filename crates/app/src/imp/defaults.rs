//! Non-secret settings in the user defaults (`NSUserDefaults`), as strings.

use objc2::runtime::AnyObject;
use objc2_foundation::{NSString, NSUserDefaults};

use crate::settings::Settings;

/// The stored settings; missing or invalid values fall back to defaults.
pub fn load() -> Settings {
    let d = NSUserDefaults::standardUserDefaults();
    Settings::from_defaults(|key| {
        d.stringForKey(&NSString::from_str(key))
            .map(|s| s.to_string())
    })
}

/// Store `settings`.
pub fn save(settings: &Settings) {
    let d = NSUserDefaults::standardUserDefaults();
    for (key, value) in settings.to_defaults() {
        let value = NSString::from_str(&value);
        let object: &AnyObject = &value;
        // SAFETY: the value is an NSString, a property-list type, which is
        // what `setObject:forKey:` requires.
        unsafe { d.setObject_forKey(Some(object), &NSString::from_str(key)) };
    }
}
