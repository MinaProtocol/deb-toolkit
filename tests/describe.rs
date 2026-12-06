//! End-to-end tests for `deb-toolkit describe`, on real packages from
//! `dpkg-deb`.
//!
//! The rules at unit level live in `src/describe.rs`. These tests prove that
//! the rules reach the command line, and that the shared-library rule reads a
//! dpkg database.
//!
//! Skipped when `dpkg-deb` or `dpkg-query` isn't on PATH.

mod common;
use common::*;
use pretty_assertions::assert_eq;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn describe(deb: &Path, admindir: &Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_deb-toolkit"))
        .arg("describe")
        .arg("--dpkg-admindir")
        .arg(admindir)
        .args(extra)
        .arg(deb)
        .output()
        .expect("spawn deb-toolkit")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// A dpkg database with the given installed packages and their files.
fn dpkg_database(root: &Path, packages: &[(&str, &[&str])]) -> PathBuf {
    let dir = root.join("dpkg");
    std::fs::create_dir_all(dir.join("info")).unwrap();
    std::fs::create_dir_all(dir.join("updates")).unwrap();
    let mut status = String::new();
    for (name, files) in packages {
        status.push_str(&format!(
            "Package: {}\nStatus: install ok installed\nArchitecture: amd64\n\
             Version: 1.0\nMaintainer: Test <test@example.com>\nDescription: test\n\n",
            name
        ));
        let list = files
            .iter()
            .map(|file| format!("{}\n", file))
            .collect::<String>();
        std::fs::write(dir.join("info").join(format!("{}.list", name)), list).unwrap();
    }
    std::fs::write(dir.join("status"), status).unwrap();
    dir
}

struct Scene {
    dir: tempfile::TempDir,
    deb: PathBuf,
    admindir: PathBuf,
}

fn scene(fixture: DebFixture) -> Scene {
    let dir = tempfile::tempdir().unwrap();
    let deb = fixture.build(&dir.path().join("package.deb"));
    let admindir = dpkg_database(
        dir.path(),
        &[
            (
                "libfoo1",
                &["/.", "/usr/lib", "/usr/lib/x86_64-linux-gnu/libfoo.so.1.2"],
            ),
            ("tzdata", &["/.", "/usr/share/zoneinfo/UTC"]),
        ],
    );
    Scene { dir, deb, admindir }
}

/// The files of the test package. Each directory gets a mode, because the
/// mode of a new directory depends on the umask of the caller.
fn with_files(fixture: DebFixture, data: &[u8]) -> DebFixture {
    let mut fixture = fixture
        .file("/usr/local/bin/tool", b"#!/bin/sh\n".to_vec())
        .mode("/usr/local/bin/tool", 0o755)
        .symlink("/usr/local/bin/alias", "tool")
        .file("/etc/x/data-1.2.txt", data.to_vec())
        .mode("/etc/x/data-1.2.txt", 0o644)
        .file("/etc/tree/one.txt", b"one\n".to_vec())
        .mode("/etc/tree/one.txt", 0o644);
    for directory in [
        "/",
        "/etc",
        "/etc/tree",
        "/etc/x",
        "/usr",
        "/usr/local",
        "/usr/local/bin",
    ] {
        fixture = fixture.mode(directory, 0o755);
    }
    fixture
}

fn fixture() -> DebFixture {
    with_files(
        DebFixture::new("mina-x")
            .version("1.2.3")
            .depends("libfoo1 (>= 1.0), tzdata, mina-y (=1.2.3)")
            .field("Suggests", "jq")
            .field("Provides", "mina-base (=1.2.3)")
            .field("Replaces", "mina-old (<< 1.2.3)")
            .field("Breaks", "mina-old (<< 1.2.3)")
            .field("Conflicts", "mina-z")
            .description("A test package\n Built from abcdef0 by build 7\n More text"),
        b"data\n",
    )
}

#[test]
fn a_package_is_described_with_its_fields_and_files() {
    skip_unless!("dpkg-deb");
    skip_unless!("dpkg-query");
    let s = scene(fixture());
    let out = describe(&s.deb, &s.admindir, &[]);
    assert_eq!(out.status.code(), Some(0), "{:?}", out);
    assert_eq!(
        stdout(&out),
        "Package: mina-x\n\
         Version: @VERSION@\n\
         Architecture: any\n\
         Depends: tzdata, mina-y (= @VERSION@)\n\
         Shared-Libraries: computed\n\
         Suggests: jq\n\
         Provides: mina-base (= @VERSION@)\n\
         Replaces: mina-old (<< @VERSION@)\n\
         Breaks: mina-old (<< @VERSION@)\n\
         Conflicts: mina-z\n\
         Description: A test package\n \
         More text\n\
         Files:\n\
         drwxr-xr-x root/root /\n\
         drwxr-xr-x root/root /etc/\n\
         drwxr-xr-x root/root /etc/tree/\n\
         -rw-r--r-- root/root /etc/tree/one.txt\n\
         drwxr-xr-x root/root /etc/x/\n\
         -rw-r--r-- root/root /etc/x/data-1.2.txt\n\
         drwxr-xr-x root/root /usr/\n\
         drwxr-xr-x root/root /usr/local/\n\
         drwxr-xr-x root/root /usr/local/bin/\n\
         lrwxrwxrwx root/root /usr/local/bin/alias -> tool\n\
         -rwxr-xr-x root/root /usr/local/bin/tool\n"
    );
}

#[test]
fn the_description_does_not_depend_on_the_version_or_the_architecture() {
    skip_unless!("dpkg-deb");
    skip_unless!("dpkg-query");
    let first = scene(fixture());
    let second = scene(with_files(
        DebFixture::new("mina-x")
            .version("9.9.9-rc1")
            .architecture("arm64")
            .depends("libfoo1 (>= 1.0), tzdata, mina-y (=9.9.9-rc1)")
            .field("Suggests", "jq")
            .field("Provides", "mina-base (=9.9.9-rc1)")
            .field("Replaces", "mina-old (<< 9.9.9-rc1)")
            .field("Breaks", "mina-old (<< 9.9.9-rc1)")
            .field("Conflicts", "mina-z")
            .description("A test package\n Built from 1234567 by build 8\n More text"),
        b"other data\n",
    ));
    assert_eq!(
        stdout(&describe(&first.deb, &first.admindir, &[])),
        stdout(&describe(&second.deb, &second.admindir, &[]))
    );
}

#[test]
fn a_dependency_that_is_not_installed_is_printed() {
    skip_unless!("dpkg-deb");
    skip_unless!("dpkg-query");
    let s = scene(fixture());
    let empty = dpkg_database(&s.dir.path().join("empty"), &[]);
    let text = stdout(&describe(&s.deb, &empty, &[]));
    assert!(
        text.contains("Depends: libfoo1 (>= 1.0), tzdata, mina-y (= @VERSION@)\n"),
        "{}",
        text
    );
    assert!(text.contains("Shared-Libraries: no\n"), "{}", text);
}

#[test]
fn a_mask_prints_a_label_and_an_omitted_file_takes_its_directory() {
    skip_unless!("dpkg-deb");
    skip_unless!("dpkg-query");
    let s = scene(fixture());
    let out = describe(
        &s.deb,
        &s.admindir,
        &[
            "--mask",
            "one.txt",
            "@NAME@",
            "--mask",
            "",
            "@EMPTY@",
            "--mask",
            "1.2",
            "@TAG@",
            "--omit",
            "/etc/x/data-1.2.txt",
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{:?}", out);
    let text = stdout(&out);
    let etc: Vec<&str> = text
        .lines()
        .filter(|line| line.contains(" /etc/"))
        .collect();
    assert_eq!(
        etc,
        [
            "drwxr-xr-x root/root /etc/",
            "drwxr-xr-x root/root /etc/tree/",
            "-rw-r--r-- root/root /etc/tree/@NAME@",
        ]
    );
    assert!(!text.contains("@EMPTY@"), "{}", text);
    // The version is already a label when --mask runs.
    assert!(text.contains("Version: @VERSION@\n"), "{}", text);
    assert!(!text.contains("@TAG@"), "{}", text);
}

#[test]
fn a_first_mask_runs_before_the_version_is_a_label() {
    skip_unless!("dpkg-deb");
    skip_unless!("dpkg-query");
    let s = scene(fixture());
    let out = describe(
        &s.deb,
        &s.admindir,
        &["--mask-first", "mina-y (= 1.2.3)", "mina-y (= @Y@)"],
    );
    let text = stdout(&out);
    assert!(
        text.contains("Depends: tzdata, mina-y (= @Y@)\n"),
        "{}",
        text
    );
    assert!(
        text.contains("Provides: mina-base (= @VERSION@)\n"),
        "{}",
        text
    );
}

#[test]
fn a_file_that_is_not_a_package_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("not-a.deb");
    std::fs::write(&file, b"text\n").unwrap();
    let out = describe(&file, dir.path(), &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stdout(&out).is_empty());

    let out = describe(&dir.path().join("absent.deb"), dir.path(), &[]);
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn an_option_without_its_two_values_is_a_usage_error() {
    let out = Command::new(env!("CARGO_BIN_EXE_deb-toolkit"))
        .args(["describe", "--mask", "text"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}
