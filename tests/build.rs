//! A program must not tell who built it.

mod common;
use common::Home;
use std::process::Command;

fn script(name: &str, home: &str, args: &[&str]) -> (i32, String) {
    let path = format!("{}/scripts/{name}", env!("CARGO_MANIFEST_DIR"));
    // Cargo sets variables with such names too. Some shells drop them.
    let out = Command::new(path).args(args).env("HOME", home).env("A_NAME-WITH-HYPHENS", "kept").output().unwrap();
    (out.status.code().unwrap(), String::from_utf8(out.stdout).unwrap())
}

#[test]
fn the_check_finds_the_home_folder_in_a_program() {
    let home = Home::new();
    let good = home.write("good", b"\0\xff/build/.cargo/registry/src/x.rs\0").display().to_string();
    let bad = home.write("bad", b"\0\xff/home/me/.cargo/registry/src/x.rs\0").display().to_string();
    assert_eq!(script("check-binary.sh", "/home/me", &[&good]).0, 0);
    assert_eq!(script("check-binary.sh", "/home/me", &[&bad]).0, 1);
    // Nothing to look at, or nothing to look for, is not a success.
    assert_eq!(script("check-binary.sh", "/home/me", &["/no/such/program"]).0, 2);
    assert_eq!(script("check-binary.sh", "", &[&bad]).0, 2);
}

/// `file!()` of a crate below the home folder, as the compiler writes it.
#[test]
fn builds_in_this_folder_leave_the_home_folder_out() {
    let home = Home::new();
    let root = home.dir.path().canonicalize().unwrap();
    let source = home.write("dep/main.rs", "fn main() { println!(\"{} {}\", file!(), env!(\"A_NAME-WITH-HYPHENS\")) }");
    let source = root.join(source.strip_prefix(home.dir.path()).unwrap()).display().to_string();
    // The one in PATH can be rustup's, which looks for its data in HOME.
    let sysroot = Command::new("rustc").args(["--print", "sysroot"]).output().unwrap().stdout;
    let rustc = format!("{}/bin/rustc", String::from_utf8(sysroot).unwrap().trim());
    let program = root.join("program").display().to_string();
    let args = [rustc.as_str(), &source, "-o", &program];
    assert_eq!(script("rustc.sh", home.dir.path().to_str().unwrap(), &args).0, 0);
    let said = Command::new(&program).output().unwrap();
    assert_eq!(String::from_utf8(said.stdout).unwrap(), "/build/dep/main.rs kept\n");
    let config = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/.cargo/config.toml")).unwrap();
    assert!(config.contains("rustc-wrapper = \"scripts/rustc.sh\""));
}
