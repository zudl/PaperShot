use std::fs;
use std::path::PathBuf;

include!("../brand/brand.rs");

const ICON: u16 = 3;
const GROUP: u16 = 14;
const VERSION: u16 = 16;
/// The icon of the application among the groups of icons.res; the others are of the tray.
const APPLICATION: u16 = 1;

fn main() {
    println!("cargo:rerun-if-changed=../brand");
    name_the_crate();
    println!("cargo:rerun-if-env-changed=NOTICES");
    let notices = std::env::var_os("NOTICES").map(|file| fs::read(file).unwrap());
    let file = PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("THIRD_PARTY.md");
    fs::write(file, notices.unwrap_or_default()).unwrap();
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let directory = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let manifest = directory.join("app.manifest");
    let icons = directory.join("icons.res");
    println!("cargo:rerun-if-changed={}", manifest.display());
    println!("cargo:rerun-if-changed={}", icons.display());

    let mut resources = fs::read(icons).unwrap();
    if let Some(own) = brand("BRAND_WINDOWS_ICON") {
        println!("cargo:rerun-if-changed={own}");
        resources = with_icon(&resources, &fs::read(own).unwrap());
    }
    resources.extend(resource(VERSION, 1, &version()));
    let file = PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("app.res");
    fs::write(&file, resources).unwrap();
    println!("cargo:rustc-link-arg-bins={}", file.display());
    // Its version is what l2/update.sh replaces.
    println!("cargo:rustc-link-arg-examples={}", file.display());
    // Tests and examples too: without it they do not find `TaskDialogIndirect` and do not start.
    println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg=/MANIFESTUAC:NO");
    println!("cargo:rustc-link-arg=/MANIFESTINPUT:{}", manifest.display());
}

fn word(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap())
}

fn long(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn align(bytes: &mut Vec<u8>) {
    bytes.resize(bytes.len().next_multiple_of(4), 0);
}

/// An entry of a compiled resource file: no resource compiler is needed.
fn resource(kind: u16, id: u16, data: &[u8]) -> Vec<u8> {
    let mut entry = [(data.len() as u32).to_le_bytes(), 32_u32.to_le_bytes()].concat();
    for ordinal in [u16::MAX, kind, u16::MAX, id] {
        entry.extend(ordinal.to_le_bytes());
    }
    entry.resize(32, 0);
    entry.extend(data);
    align(&mut entry);
    entry
}

/// `resources` with the images of the .ico file `own` as the icon of the application.
fn with_icon(resources: &[u8], own: &[u8]) -> Vec<u8> {
    const FIRST: u16 = 1000;
    let mut kept = Vec::new();
    let mut at = 0;
    while at < resources.len() {
        let (size, header) = (
            long(resources, at) as usize,
            long(resources, at + 4) as usize,
        );
        let next = at + (header + size).next_multiple_of(4);
        if (word(resources, at + 10), word(resources, at + 14)) != (GROUP, APPLICATION) {
            kept.extend(&resources[at..next]);
        }
        at = next;
    }
    let count = word(own, 4);
    let mut group = own[..6].to_vec();
    for index in 0..count {
        let entry = &own[6 + 16 * usize::from(index)..][..16];
        let (size, start) = (long(entry, 8) as usize, long(entry, 12) as usize);
        let id = FIRST + index;
        kept.extend(resource(ICON, id, &own[start..start + size]));
        group.extend(&entry[..12]);
        group.extend(id.to_le_bytes());
    }
    kept.extend(resource(GROUP, APPLICATION, &group));
    kept
}

/// What the properties of the .exe show: `VS_VERSIONINFO`.
fn version() -> Vec<u8> {
    let name = brand("BRAND_NAME").expect("a name");
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let part = |part: &str| -> u32 {
        let value = std::env::var(format!("CARGO_PKG_VERSION_{part}")).unwrap();
        value.parse().unwrap()
    };
    let numbers = [part("MAJOR") << 16 | part("MINOR"), part("PATCH") << 16];
    let fixed = [
        0xfeef_04bd,
        0x1_0000,
        numbers[0],
        numbers[1],
        numbers[0],
        numbers[1],
    ]
    // Flags, for NT, an application.
    .into_iter()
    .chain([0x3f, 0, 0x4_0004, 1, 0, 0, 0])
    .flat_map(u32::to_le_bytes)
    .collect::<Vec<_>>();
    let strings = [
        ("CompanyName", &name),
        ("FileDescription", &name),
        ("FileVersion", &version),
        ("LegalCopyright", &name),
        ("ProductName", &name),
        ("ProductVersion", &version),
    ]
    .map(|(key, value)| {
        let value = wide(value);
        block(key, 1, value.len() / 2, &value, &[])
    });
    // English, UTF-16.
    let table = block("040904B0", 1, 0, &[], &strings);
    let language = block("Translation", 0, 4, &[0x09, 0x04, 0xb0, 0x04], &[]);
    let parts = [
        block("StringFileInfo", 1, 0, &[], &[table]),
        block("VarFileInfo", 1, 0, &[], &[language]),
    ];
    block("VS_VERSION_INFO", 0, fixed.len(), &fixed, &parts)
}

fn wide(text: &str) -> Vec<u8> {
    let units = text.encode_utf16().chain([0]);
    units.flat_map(u16::to_le_bytes).collect()
}

/// `kind`: 1 text, whose length is in characters, 0 binary.
fn block(key: &str, kind: u16, length: usize, value: &[u8], children: &[Vec<u8>]) -> Vec<u8> {
    let mut block = vec![0; 2];
    block.extend((length as u16).to_le_bytes());
    block.extend(kind.to_le_bytes());
    block.extend(wide(key));
    align(&mut block);
    block.extend(value);
    for child in children {
        align(&mut block);
        block.extend(child);
    }
    let size = (block.len() as u16).to_le_bytes();
    block[..2].copy_from_slice(&size);
    block
}
