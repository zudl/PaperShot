// An application without windows around the real replacement: l2/update.sh of each system.
//   <app> --update <file> <version> <folder>   unpacks in the folder, starts the new copy, ends; each step when told by a line
//   <app>                                      says in started.txt beside the application which version runs, and its server
//                                              in the settings of ../data
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::process::exit;

use papershot_core::keymap::Platform;
use papershot_core::settings::{FILE, Settings};
use papershot_core::update::{Program, REPLACE, System, replace};

fn run<S: System>() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let installed = S::installed().expect("an application");
    let version = S::version(&installed).expect("a version");
    let tell = |what: &str| {
        let log = installed.with_file_name("started.txt");
        let mut log = OpenOptions::new().create(true).append(true).open(log).expect("a log");
        writeln!(log, "{version} {what}").expect("a line");
    };
    let told = || std::io::stdin().read_line(&mut String::new()).expect("a line");
    match arguments.first().map(String::as_str) {
        Some(REPLACE) => {
            println!("waits");
            replace::<S>().expect("a start");
        }
        Some("--update") => {
            let (file, folder) = (Path::new(&arguments[1]), Path::new(&arguments[3]));
            let Some(new) = Program::unpack::<S>(file, folder, &arguments[2]) else {
                println!("refused");
                exit(3)
            };
            println!("unpacked");
            told();
            if let Err(error) = new.start::<S>() {
                println!("{error}");
                exit(3)
            }
            told();
            tell("ends");
        }
        other => {
            let root = installed.ancestors().nth(2).expect("a folder");
            let settings = Settings::load(&root.join("data").join(FILE), Platform::Mac);
            let server = settings.expect("settings").server.origin();
            let server = server.map_or(String::new(), |server| format!("with {server}"));
            tell(&format!("starts {}{server}", other.unwrap_or_default()));
        }
    }
}
