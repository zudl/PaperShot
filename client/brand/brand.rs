fn brand(field: &str) -> Option<String> {
    println!("cargo:rerun-if-env-changed={field}");
    println!("cargo:rerun-if-env-changed=BRAND_ID");
    let set = std::env::var(field).ok().filter(|value| !value.is_empty());
    // A brand must not get the updates of the neutral build.
    if std::env::var_os("BRAND_ID").is_some() {
        return set;
    }
    set.or_else(|| neutral(field))
}

fn neutral(field: &str) -> Option<String> {
    let line = include_str!("neutral.env").lines().find_map(|line| line.strip_prefix(field));
    Some(line?.strip_prefix('=')?.to_owned()).filter(|value| !value.is_empty())
}

/// For `env!` in the crate: a text with the name in it is still a constant.
#[allow(dead_code)]
fn name_the_crate() {
    let id = brand("BRAND_ID").expect("an id");
    let folder = brand("BRAND_FOLDER").unwrap_or_else(|| id.clone());
    let server = brand("BRAND_SERVER").unwrap_or_default();
    println!("cargo:rustc-env=APP_NAME={}", brand("BRAND_NAME").expect("a name"));
    println!("cargo:rustc-env=APP_ID={id}");
    println!("cargo:rustc-env=APP_FOLDER={folder}");
    // The next update of a preset is the neutral build, which has no server.
    let (own, preset) = if Some(id) == neutral("BRAND_ID") { ("", &*server) } else { (&*server, "") };
    println!("cargo:rustc-env=APP_SERVER={own}");
    println!("cargo:rustc-env=APP_PRESET={preset}");
    let updates = ["BRAND_UPDATES", "BRAND_UPDATE_KEY"].map(|field| brand(field).unwrap_or_default());
    assert!(updates[0].is_empty() == updates[1].is_empty(), "BRAND_UPDATES and BRAND_UPDATE_KEY: both or none");
    println!("cargo:rustc-env=APP_UPDATES={}", updates[0]);
    println!("cargo:rustc-env=APP_UPDATE_KEY={}", updates[1]);
}
