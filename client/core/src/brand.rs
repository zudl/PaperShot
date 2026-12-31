pub const NAME: &str = env!("APP_NAME");
/// Of the captures and settings; also names what only one build may hold: two with different folders
/// do not know of each other.
pub const FOLDER: &str = env!("APP_FOLDER");
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Another id is another application, and gets no updates of this one.
pub const EDITION: &str = env!("APP_ID");
pub const UPDATES: Option<(&str, &str)> = {
    let (address, key) = (env!("APP_UPDATES"), env!("APP_UPDATE_KEY"));
    if address.is_empty() || cfg!(debug_assertions) {
        None
    } else {
        Some((address, key))
    }
};
/// `None`: the first upload asks for one.
pub const SERVER: Option<&str> = set(env!("APP_SERVER"));
/// Goes into the settings, for the updates of this build do not have it.
pub const PRESET: Option<&str> = set(env!("APP_PRESET"));

const fn set(value: &str) -> Option<&str> {
    if value.is_empty() { None } else { Some(value) }
}
