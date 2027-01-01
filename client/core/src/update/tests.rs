use std::cell::Cell;

use super::*;

// Of an invented pair of keys.
const KEY: &str = "RWSvUqPW0xBJrmaNrTHaLP9yo2ng02Rs2EBrlmy5hbm9XAU8Yeud7wKS";
const TEXT: &str = r#"{"edition":"com.example.shot","system":"macos","arch":"universal","version":"0.2.0","file":"new.zip","size":9,"sha256":"11e2defd59f47c7f2aac84d6a5d6747e98e785afffb72c8bb7b05ec74e1d663c"}"#;
const SIGNATURE: &str = "untrusted comment: test
RUSvUqPW0xBJrqjP/O+VGH+DjRho6hnUGs+zMWj0usaBgBe5rW18gXB25wE238jMPOEm1HpO4lQ9CCfBi6N7V/z3QGq2GBvxAw4=
trusted comment: test
5SRAolWZrC3kFqCBw1MW/En3FjVTbHu2sBRHBSJgMn8wUUG4+HvY1mVKPNL4cSrlaKoRkMjAqJYdFVPVSvGRAA==
";
/// The same text, signed with another key.
const FOREIGN: &str = "untrusted comment: test
RUTP9/UG9vU+s30NzsPLMazK0JImnUgMkYplaF6wdU4olv52rYVmqZHQfhI7aYe3fWK98egIuy7XjARHOXVQ5UjYQjPj14yAggs=
trusted comment: test
eN98t1OFLcUasEDKTQlLyheo3bIFvVYCc36a3tzeqFSt2vUv0EsEohGzfgnmAw7Ky8njpiC9eyYggtVypji1AQ==
";

const BUILD: Build = Build {
    key: KEY,
    edition: "com.example.shot",
    system: "macos",
    arch: "universal",
    version: "0.1.0",
};

fn found(
    build: &Build,
    text: &str,
    signature: &str,
    file: &str,
) -> Result<Option<String>, &'static str> {
    let get = |name: &str, _: u64| {
        let answer = match name {
            "new.zip" => file,
            name if name.ends_with(".minisig") => signature,
            _ => text,
        };
        Some(answer.as_bytes().to_vec())
    };
    let found = find(build, &get)?;
    Ok(found.map(|(manifest, _)| manifest.version))
}

#[test]
fn only_a_newer_whole_file_signed_for_this_build_is_taken() {
    let whole = "new bytes";
    let good = found(&BUILD, TEXT, SIGNATURE, whole);
    assert_eq!(good, Ok(Some("0.2.0".into())));

    let changed = TEXT.replace("0.2.0", "0.3.0");
    assert_eq!(found(&BUILD, &changed, SIGNATURE, whole), Err(REFUSED));
    assert_eq!(found(&BUILD, TEXT, FOREIGN, whole), Err(REFUSED));
    assert_eq!(found(&BUILD, TEXT, SIGNATURE, "new byte"), Err(REFUSED));
    assert_eq!(found(&BUILD, TEXT, SIGNATURE, "old bytes"), Err(REFUSED));

    let edition = "org.example.shot";
    assert_eq!(
        found(&Build { edition, ..BUILD }, TEXT, SIGNATURE, whole),
        Err(REFUSED)
    );
    // Its feed has the text of the other one.
    let system = "windows";
    assert_eq!(
        found(&Build { system, ..BUILD }, TEXT, SIGNATURE, whole),
        Err(REFUSED)
    );
    let arch = "x64";
    assert_eq!(
        found(&Build { arch, ..BUILD }, TEXT, SIGNATURE, whole),
        Err(REFUSED)
    );

    for version in ["0.2.0", "0.2.1", "0.10.0", "1.0.0"] {
        let newer = Build { version, ..BUILD };
        assert_eq!(found(&newer, TEXT, SIGNATURE, whole), Ok(None), "{version}");
    }
}

#[test]
fn the_server_in_the_settings_is_asked_only_when_the_common_feed_does_not_answer() {
    let common = "https://example.net/releases/latest/download";
    let feed = "https://shots.example.com/updates";
    let known = Known {
        main: "https://shots.example.com".into(),
        listed: vec!["https://two.example.org".into()],
        via: Some("https://two.example.org".into()),
        ..Known::default()
    };
    let all = feeds(common, &known);
    assert_eq!(all, [common, "https://two.example.org/updates", feed]);
    assert_eq!(feeds(common, &Known::default()), [common], "no server");
    assert_eq!(
        feeds(feed, &known),
        [feed, "https://two.example.org/updates"]
    );

    let ask = |silent: &[&str]| {
        let asked = Cell::new(0);
        let found = first(&all, |feed| {
            asked.set(asked.get() + 1);
            match silent.contains(&feed) {
                true => Err(UNREACHABLE),
                false => Ok(None::<()>),
            }
        });
        (found, asked.get())
    };
    assert_eq!(ask(&[]), (Ok(None), 1), "nothing newer is an answer");
    assert_eq!(ask(&[common]), (Ok(None), 2));
    assert_eq!(ask(&[common, &all[1]]), (Ok(None), 3));
    assert_eq!(ask(&[common, &all[1], feed]), (Err(UNREACHABLE), 3));
}

#[test]
fn the_attempt_limits_launch_checks_across_restarts() {
    let data = tempfile::tempdir().unwrap();
    let attempt = data.path().join(ATTEMPT_FILE);
    let at = 1_000_000;
    assert!(launch_due(&attempt, at));

    write_atomic(&attempt, at.to_string().as_bytes()).unwrap();
    assert!(!launch_due(&attempt, at));
    assert!(!launch_due(&attempt, at + 299_999));
    assert!(launch_due(&attempt, at + 300_000));
    assert!(launch_due(&attempt, at - 1));

    fs::write(&attempt, "invalid").unwrap();
    assert!(launch_due(&attempt, at));
}

#[test]
fn a_look_without_an_answer_does_not_count_for_the_day() {
    let data = tempfile::tempdir().unwrap();
    let (looked, looks) = channel();
    let (_ask, asked) = channel();
    thread::spawn(move || {
        let folder = data.path().join("update");
        fs::create_dir(&folder).unwrap();
        let first = Cell::new(true);
        let look = || {
            let first = first.take();
            assert_eq!(folder.exists(), first);
            assert!(data.path().join(ATTEMPT_FILE).is_file());
            looked.send(()).unwrap();
            match first {
                true => Err(UNREACHABLE),
                false => Ok(None),
            }
        };
        let (waits, on) = ([Duration::from_millis(1); 2], AtomicBool::new(true));
        watch(&asked, waits, &on, &folder, look, |_| {});
    });
    let next = |wait| looks.recv_timeout(Duration::from_millis(wait)).is_ok();
    assert!(next(5000) && next(5000));
    assert!(!next(100));
}

#[cfg(unix)]
#[test]
fn a_brand_with_half_a_feed_is_refused_and_never_gets_that_of_the_neutral_build() {
    let brand = |lines: &str| {
        let file = tempfile::NamedTempFile::new().unwrap();
        fs::write(
            &file,
            format!("BRAND_NAME=Acme\nBRAND_ID=com.example.shot\n{lines}"),
        )
        .unwrap();
        let output = Command::new("bash")
            .args([
                "-c",
                ". ../scripts/brand.sh && echo \"[$BRAND_UPDATES$BRAND_UPDATE_KEY]\"",
            ])
            .env("BRANDING", file.path())
            .output()
            .unwrap();
        let said = String::from_utf8(output.stdout).unwrap();
        (output.status.success(), said.trim().to_owned())
    };
    let updates = "BRAND_UPDATES=https://shots.example.com/updates\n";
    let key = format!("BRAND_UPDATE_KEY={KEY}\n");
    assert_eq!(brand(""), (true, "[]".into()));
    assert!(!brand(updates).0);
    assert!(!brand(&key).0);
    assert!(brand(&format!("{updates}{key}")).0);
}

#[test]
fn settings_offer_the_next_step_in_place_and_the_menu_the_same_one() {
    let ready = |program| Ready {
        version: "9.9.9".into(),
        file: "file".into(),
        sha256: String::new(),
        program,
    };
    let program = Program {
        at: "new".into(),
        seal: String::new(),
    };
    let updates = Updates::default();
    let step = |busy| updates.step(Platform::Mac, busy, |_| Default::default());
    assert_eq!(step(None).act, Some(Act::Check));
    updates.heard(News::Loading(40));
    assert_eq!(step(None).act, None);
    updates.heard(News::Found(Err(REFUSED)));
    assert_eq!(
        (step(None).act, step(None).line),
        (Some(Act::Check), REFUSED.into())
    );

    updates.heard(News::Found(Ok(Some(ready(Some(program))))));
    let menu = |busy| updates.line(busy).unwrap();
    assert_eq!(step(None).act, Some(Act::Restart));
    assert_eq!(menu(None), (format!("{} (9.9.9)", step(None).button), true));
    let busy = Some(Busy::Recording);
    assert_eq!(step(busy).act, None);
    assert_eq!(step(busy).line, Busy::Recording.sentence());
    assert!(!menu(busy).1);

    updates.heard(News::Found(Ok(Some(ready(None)))));
    assert_eq!(step(None).act, Some(Act::Show));
}
