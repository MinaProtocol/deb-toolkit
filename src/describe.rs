//! Print what a `.deb` holds, in a form that is the same for every build of
//! the same package: its control fields, and the mode, owner and path of each
//! file.
//!
//! The main use is a golden file. A build writes the description of the
//! package it made, and a test compares that with a file in the repository. A
//! change of the package then shows as a diff of that file.
//!
//! To get the same text from every build, the description leaves out what a
//! build is free to change:
//!
//!   * The `Version`, and that version in a relation field (`Depends`,
//!     `Provides`, `Replaces`, ...), is printed as `@VERSION@`.
//!   * The `Architecture` is printed as `any` unless it is `all`.
//!   * A dependency on a package that installs a shared library (a `lib*.so`
//!     file) is not printed. `dpkg-shlibdeps` computes those from the build
//!     system, and their names change with the codename. The line
//!     `Shared-Libraries: computed` shows that the package has such
//!     dependencies.
//!   * `Installed-Size`, the `Built from` line of the description, file sizes
//!     and file times are not printed.
//!
//! The caller can also give a label to a text that comes from the environment
//! ([`Options::masks`], [`Options::masks_first`]), and leave out a file that
//! is in the package only when the environment asks for it
//! ([`Options::omit`]).

use anyhow::{anyhow, bail, Context, Result};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::{self, Write as _};
use std::process::Command;

use crate::cli::DescribeArgs;
use crate::misc::check_command_exists;
use crate::package::{read_package, Entry, Package};

/// The relation fields that are printed after `Depends`, in this order.
const RELATION_FIELDS: &[&str] = &[
    "Pre-Depends",
    "Recommends",
    "Suggests",
    "Provides",
    "Replaces",
    "Breaks",
    "Conflicts",
];

const VERSION_LABEL: &str = "@VERSION@";

/// A text and the label that is printed in its place.
pub type Mask = (String, String);

#[derive(Debug, Default)]
pub struct Options {
    /// Applied to the control fields before the version becomes `@VERSION@`.
    /// Use it for a text that can have the version in it.
    pub masks_first: Vec<Mask>,
    /// Applied to the full description, after the version became `@VERSION@`.
    pub masks: Vec<Mask>,
    /// Installed paths to leave out. A directory is written with a `/` at the
    /// end, as the description prints it.
    pub omit: BTreeSet<String>,
}

impl Options {
    pub fn from_args(args: &DescribeArgs) -> Result<Options> {
        Ok(Options {
            masks_first: pairs("--mask-first", &args.masks_first)?,
            masks: pairs("--mask", &args.masks)?,
            omit: args.omit.iter().cloned().collect(),
        })
    }
}

fn pairs(option: &str, values: &[String]) -> Result<Vec<Mask>> {
    if !values.len().is_multiple_of(2) {
        bail!("{} takes a text and a label", option);
    }
    Ok(values
        .chunks(2)
        .map(|pair| (pair[0].clone(), pair[1].clone()))
        .collect())
}

/// Gives the paths that an installed package holds, one for each line, or
/// `None` when the package is not installed.
type InstalledFiles<'a> = dyn Fn(&str) -> Result<Option<String>> + 'a;

/// Ask `dpkg-query` for the files of an installed package.
fn dpkg_query_files(admindir: Option<&str>, package: &str) -> Result<Option<String>> {
    let mut command = Command::new("dpkg-query");
    if let Some(dir) = admindir {
        command.arg(format!("--admindir={}", dir));
    }
    let output = command
        .arg("-L")
        .arg(package)
        .output()
        .context("Running dpkg-query")?;
    Ok(output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned()))
}

fn replace_all(text: &mut String, masks: &[Mask]) {
    for (from, label) in masks {
        // An empty text is a value that the environment did not set.
        if !from.is_empty() {
            *text = text.replace(from.as_str(), label);
        }
    }
}

/// The name of the package in one entry of a relation field: the first
/// alternative, without its version and its architecture restriction.
fn dependency_name(entry: &str) -> &str {
    entry
        .split(|c: char| c.is_whitespace() || c == '(')
        .next()
        .unwrap_or("")
}

/// One alternative of a relation, as dpkg prints it: `name (operator version)`
/// with one space on each side of the operator's version.
fn normalize_alternative(alternative: &str) -> String {
    let alternative = alternative.trim();
    let Some((name, rest)) = alternative.split_once('(') else {
        return alternative.to_string();
    };
    let Some((constraint, after)) = rest.split_once(')') else {
        return alternative.to_string();
    };
    let constraint = constraint.trim();
    let version = constraint.trim_start_matches(['<', '>', '=']);
    // dpkg reads the obsolete `<` and `>` as `<=` and `>=`.
    let operator = match &constraint[..constraint.len() - version.len()] {
        "<" => "<=",
        ">" => ">=",
        operator => operator,
    };
    let mut text = format!("{} ({} {})", name.trim(), operator, version.trim());
    if !after.trim().is_empty() {
        text.push(' ');
        text.push_str(after.trim());
    }
    text
}

/// One entry of a relation field, as dpkg prints it. An entry can have
/// alternatives: `a (>= 1) | b`.
fn normalize_entry(entry: &str) -> String {
    entry
        .split('|')
        .map(normalize_alternative)
        .collect::<Vec<_>>()
        .join(" | ")
}

/// A relation field, as `dpkg-deb -f` prints it. The package can spell
/// `a(>=1),b`; the description always has `a (>= 1), b`.
fn normalize_relation(value: &str) -> String {
    value
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(normalize_entry)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Split `Depends` into the entries to print, and tell if an entry was left
/// out because its package installs a shared library.
fn split_depends(
    depends: &str,
    architecture: &str,
    installed_files: &InstalledFiles,
) -> Result<(Vec<String>, bool)> {
    let shared_library = Regex::new(r"/lib[^/]*\.so(\.[0-9.]+)?$").expect("a valid pattern");
    let mut kept = Vec::new();
    let mut computed = false;
    for entry in depends.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        let name = dependency_name(entry);
        // With the same package installed for two architectures, dpkg wants
        // the architecture in the name.
        let files = match installed_files(name)? {
            Some(files) => Some(files),
            None => installed_files(&format!("{}:{}", name, architecture))?,
        };
        let installs_library = files
            .map(|files| files.lines().any(|path| shared_library.is_match(path)))
            .unwrap_or(false);
        if installs_library {
            computed = true;
        } else {
            kept.push(normalize_entry(entry));
        }
    }
    Ok((kept, computed))
}

/// The description text without the lines that a build is free to change:
/// each line has one space at its start, and the blank lines and the
/// `Built from` line are left out.
fn description_lines(value: &str) -> String {
    let mut out = String::new();
    for line in value.split('\n') {
        let line = line.trim_start_matches(' ');
        if line.is_empty() || line.starts_with("Built from ") {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push(' ');
        out.push_str(line);
    }
    out
}

/// The mode of an entry as `tar -tv` prints it, for example `-rwxr-xr-x`.
fn mode_text(entry: &Entry) -> String {
    let kind = match entry.kind {
        "directory" => 'd',
        "symlink" => 'l',
        "hardlink" => 'h',
        "character device" => 'c',
        "block device" => 'b',
        "fifo" => 'p',
        _ => '-',
    };
    let bit = |mask: u32, yes: char| if entry.mode & mask != 0 { yes } else { '-' };
    // The execute position also shows the set-user-ID, set-group-ID and
    // sticky bits.
    let execute = |execute_mask: u32, special_mask: u32, with: char, without: char| match (
        entry.mode & special_mask != 0,
        entry.mode & execute_mask != 0,
    ) {
        (true, true) => with,
        (true, false) => without,
        (false, true) => 'x',
        (false, false) => '-',
    };
    let mut text = String::with_capacity(10);
    text.push(kind);
    text.push(bit(0o400, 'r'));
    text.push(bit(0o200, 'w'));
    text.push(execute(0o100, 0o4000, 's', 'S'));
    text.push(bit(0o040, 'r'));
    text.push(bit(0o020, 'w'));
    text.push(execute(0o010, 0o2000, 's', 'S'));
    text.push(bit(0o004, 'r'));
    text.push(bit(0o002, 'w'));
    text.push(execute(0o001, 0o1000, 't', 'T'));
    text
}

/// The owner as `tar -tv` prints it: the names, or the numbers when the
/// archive has no names.
fn owner_text(entry: &Entry) -> String {
    let name = |name: &str, id: u64| {
        if name.is_empty() {
            id.to_string()
        } else {
            name.to_string()
        }
    };
    format!(
        "{}/{}",
        name(&entry.user, entry.uid),
        name(&entry.group, entry.gid)
    )
}

/// The path with what follows it on the line. The lines are in the order of
/// this text.
fn path_text(path: &str, entry: &Entry) -> String {
    let mut text = path.to_string();
    if entry.kind == "directory" && !text.ends_with('/') {
        text.push('/');
    }
    match (&entry.link, entry.kind) {
        (Some(target), "hardlink") => {
            let _ = write!(text, " link to {}", target);
        }
        (Some(target), _) => {
            let _ = write!(text, " -> {}", target);
        }
        (None, _) => {}
    }
    text
}

/// The installed path of an entry: a directory has a `/` at its end.
fn installed_path(path: &str, entry: &Entry) -> String {
    if entry.kind == "directory" && !path.ends_with('/') {
        format!("{}/", path)
    } else {
        path.to_string()
    }
}

/// One line for each entry of the package, without the entries in `omit`.
/// A directory that held only omitted entries is left out too.
fn file_lines(package: &Package, omit: &BTreeSet<String>) -> Vec<String> {
    // Key: the installed path. Value: the sort key and the line.
    let mut lines: BTreeMap<String, (String, String)> = BTreeMap::new();
    let mut left_out = Vec::new();

    let root = package.root.iter().map(|entry| ("/", entry));
    let entries = package
        .entries
        .iter()
        .map(|(path, entry)| (path.as_str(), entry));
    for (path, entry) in root.chain(entries) {
        let installed = installed_path(path, entry);
        if omit.contains(&installed) {
            left_out.push(installed);
            continue;
        }
        let key = path_text(path, entry);
        let line = format!("{} {} {}", mode_text(entry), owner_text(entry), key);
        lines.insert(installed, (key, line));
    }

    for path in left_out {
        let mut dir = parent_directory(&path);
        while let Some(parent) = dir {
            if parent == "/" {
                break;
            }
            let used = lines
                .keys()
                .any(|other| *other != parent && other.starts_with(&parent));
            if used {
                break;
            }
            lines.remove(&parent);
            dir = parent_directory(&parent);
        }
    }

    let mut sorted: Vec<(String, String)> = lines.into_values().collect();
    sorted.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    sorted.into_iter().map(|(_, line)| line).collect()
}

/// `/etc/mina/file` and `/etc/mina/` give `/etc/mina/` and `/etc/`.
fn parent_directory(path: &str) -> Option<String> {
    let trimmed = path.strip_suffix('/').unwrap_or(path);
    let at = trimmed.rfind('/')?;
    Some(trimmed[..=at].to_string())
}

fn describe_package(
    package: &Package,
    options: &Options,
    installed_files: &InstalledFiles,
) -> Result<String> {
    let field = |name: &str| -> &str {
        package
            .fields
            .get(&name.to_ascii_lowercase())
            .map(|field| field.value.as_str())
            .unwrap_or("")
    };
    let version = field("Version");
    let architecture = field("Architecture");

    let mut out = String::new();
    let _ = writeln!(out, "Package: {}", field("Package"));
    let _ = writeln!(out, "Version: {}", version);
    let shown_architecture = if architecture == "all" { "all" } else { "any" };
    let _ = writeln!(out, "Architecture: {}", shown_architecture);

    let (kept, computed) = split_depends(field("Depends"), architecture, installed_files)?;
    if !kept.is_empty() {
        let _ = writeln!(out, "Depends: {}", kept.join(", "));
    }
    let libraries = if computed { "computed" } else { "no" };
    let _ = writeln!(out, "Shared-Libraries: {}", libraries);

    for name in RELATION_FIELDS {
        let value = normalize_relation(field(name));
        if !value.is_empty() {
            let _ = writeln!(out, "{}: {}", name, value);
        }
    }

    replace_all(&mut out, &options.masks_first);
    if !version.is_empty() {
        out = out.replace(version, VERSION_LABEL);
    }

    let _ = writeln!(
        out,
        "Description:{}",
        description_lines(field("Description"))
    );

    out.push_str("Files:\n");
    for line in file_lines(package, &options.omit) {
        out.push_str(&line);
        out.push('\n');
    }

    replace_all(&mut out, &options.masks);
    Ok(out)
}

/// Describe the package at `deb`, with the dpkg database of this system, or
/// the database in `admindir`.
pub fn describe(deb: &str, options: &Options, admindir: Option<&str>) -> Result<String> {
    let package = read_package(deb)?;
    let has_depends = package
        .fields
        .get("depends")
        .is_some_and(|field| !field.value.trim().is_empty());
    if has_depends {
        check_command_exists("dpkg-query")?;
    }
    describe_package(&package, options, &|name| dpkg_query_files(admindir, name))
}

/// Run the `describe` command.
pub fn run(args: &DescribeArgs) -> Result<()> {
    let options = Options::from_args(args)?;
    let text = describe(&args.deb, &options, args.dpkg_admindir.as_deref())?;

    // A closed pipe, for example from `| head`, is not an error here.
    match io::stdout().write_all(text.as_bytes()) {
        Err(err) if err.kind() != io::ErrorKind::BrokenPipe => {
            Err(anyhow!("Writing the description: {}", err))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::Field;
    use pretty_assertions::assert_eq;

    fn entry(kind: &'static str, mode: u32) -> Entry {
        Entry {
            kind,
            mode,
            uid: 0,
            gid: 0,
            user: "root".to_string(),
            group: "root".to_string(),
            mtime: 0,
            size: 0,
            sha256: None,
            link: None,
        }
    }

    fn package(fields: &[(&str, &str)], entries: &[(&str, Entry)]) -> Package {
        let mut package = Package::default();
        for (name, value) in fields {
            package.fields.insert(
                name.to_ascii_lowercase(),
                Field {
                    name: name.to_string(),
                    value: value.to_string(),
                },
            );
        }
        for (path, entry) in entries {
            package.entries.insert(path.to_string(), entry.clone());
        }
        package.root = Some(entry("directory", 0o755));
        package
    }

    /// `libssl3` and `libfoo1` install a shared library; `libpq-dev` is
    /// installed only under its name with the architecture.
    fn installed(name: &str) -> Result<Option<String>> {
        Ok(match name {
            "libssl3" => Some("/.\n/usr/lib/x86_64-linux-gnu/libssl.so.3\n".to_string()),
            "libfoo1:amd64" => Some("/usr/lib/libfoo.so\n".to_string()),
            "tzdata" => Some("/usr/share/zoneinfo/UTC\n/usr/share/doc/also.so.txt\n".to_string()),
            _ => None,
        })
    }

    fn text(package: &Package, options: &Options) -> String {
        describe_package(package, options, &installed).unwrap()
    }

    #[test]
    fn control_fields_and_files_are_printed_in_a_fixed_form() {
        let mut link = entry("symlink", 0o777);
        link.link = Some("tool".to_string());
        let package = package(
            &[
                ("Package", "mina-x"),
                ("Version", "1.2.3"),
                ("Architecture", "amd64"),
                ("Installed-Size", "42"),
                (
                    "Depends",
                    "libssl3 (>= 3.0), tzdata, mina-y (=1.2.3), libfoo1",
                ),
                ("Suggests", "jq"),
                ("Provides", "mina-base (=1.2.3)"),
                ("Replaces", "mina-old (<< 1.2.3)"),
                ("Breaks", "mina-old (<< 1.2.3)"),
                ("Conflicts", "mina-z"),
                ("Pre-Depends", "dpkg"),
                ("Recommends", "curl"),
                (
                    "Description",
                    "A test package\n  Built from abcdef by build 7\n .\n More text",
                ),
            ],
            &[
                ("/usr", entry("directory", 0o755)),
                ("/usr/bin", entry("directory", 0o755)),
                ("/usr/bin/tool", entry("file", 0o755)),
                ("/usr/bin/alias", link),
                ("/usr/bin/data", entry("file", 0o644)),
            ],
        );
        assert_eq!(
            text(&package, &Options::default()),
            "Package: mina-x\n\
             Version: @VERSION@\n\
             Architecture: any\n\
             Depends: tzdata, mina-y (= @VERSION@)\n\
             Shared-Libraries: computed\n\
             Pre-Depends: dpkg\n\
             Recommends: curl\n\
             Suggests: jq\n\
             Provides: mina-base (= @VERSION@)\n\
             Replaces: mina-old (<< @VERSION@)\n\
             Breaks: mina-old (<< @VERSION@)\n\
             Conflicts: mina-z\n\
             Description: A test package\n \
             .\n \
             More text\n\
             Files:\n\
             drwxr-xr-x root/root /\n\
             drwxr-xr-x root/root /usr/\n\
             drwxr-xr-x root/root /usr/bin/\n\
             lrwxrwxrwx root/root /usr/bin/alias -> tool\n\
             -rw-r--r-- root/root /usr/bin/data\n\
             -rwxr-xr-x root/root /usr/bin/tool\n"
        );
    }

    #[test]
    fn a_package_for_all_architectures_with_no_dependency() {
        let package = package(
            &[
                ("Package", "mina-meta"),
                ("Version", "1"),
                ("Architecture", "all"),
                ("Description", "A metapackage"),
            ],
            &[],
        );
        assert_eq!(
            text(&package, &Options::default()),
            "Package: mina-meta\n\
             Version: @VERSION@\n\
             Architecture: all\n\
             Shared-Libraries: no\n\
             Description: A metapackage\n\
             Files:\n\
             drwxr-xr-x root/root /\n"
        );
    }

    #[test]
    fn a_description_with_no_first_line_starts_at_the_next_line() {
        assert_eq!(
            description_lines("\n Extended text\n   \n .\n"),
            " Extended text\n ."
        );
        assert_eq!(description_lines(""), "");
    }

    #[test]
    fn a_dependency_is_found_by_its_first_alternative_without_version() {
        assert_eq!(dependency_name("libc6 (>= 2.34)"), "libc6");
        assert_eq!(dependency_name("libc6(>= 2.34)"), "libc6");
        assert_eq!(dependency_name("a | b"), "a");
        assert_eq!(dependency_name("libfoo1:any"), "libfoo1:any");
    }

    #[test]
    fn a_relation_is_printed_as_dpkg_prints_it() {
        assert_eq!(
            normalize_relation("a(=1.2.3),b (>=  2) ,c|d(<<3), e ( > 4 ), f (< 5)"),
            "a (= 1.2.3), b (>= 2), c | d (<< 3), e (>= 4), f (<= 5)"
        );
        assert_eq!(normalize_relation("mina-logproc"), "mina-logproc");
        assert_eq!(normalize_relation("a (>= 1) [amd64]"), "a (>= 1) [amd64]");
        assert_eq!(normalize_relation("broken (>= 1"), "broken (>= 1");
        assert_eq!(normalize_relation(""), "");
    }

    #[test]
    fn only_a_path_that_ends_as_a_shared_library_counts() {
        let (kept, computed) =
            split_depends("tzdata, unknown, , libfoo1", "amd64", &installed).unwrap();
        assert_eq!(kept, ["tzdata", "unknown"]);
        assert!(computed);

        let (kept, computed) = split_depends("", "amd64", &installed).unwrap();
        assert!(kept.is_empty());
        assert!(!computed);
    }

    #[test]
    fn modes_show_the_special_bits_as_tar_does() {
        assert_eq!(mode_text(&entry("file", 0o4755)), "-rwsr-xr-x");
        assert_eq!(mode_text(&entry("file", 0o4644)), "-rwSr--r--");
        assert_eq!(mode_text(&entry("file", 0o2755)), "-rwxr-sr-x");
        assert_eq!(mode_text(&entry("directory", 0o1777)), "drwxrwxrwt");
        assert_eq!(mode_text(&entry("directory", 0o1770)), "drwxrwx--T");
        assert_eq!(mode_text(&entry("hardlink", 0o644)), "hrw-r--r--");
        assert_eq!(mode_text(&entry("fifo", 0o600)), "prw-------");
    }

    #[test]
    fn an_owner_without_a_name_is_printed_as_a_number() {
        let mut numeric = entry("file", 0o644);
        numeric.user.clear();
        numeric.uid = 1000;
        assert_eq!(owner_text(&numeric), "1000/root");
    }

    #[test]
    fn a_hard_link_names_the_installed_path_of_its_target() {
        let mut link = entry("hardlink", 0o755);
        link.link = Some("/usr/bin/tool".to_string());
        assert_eq!(
            path_text("/usr/bin/copy", &link),
            "/usr/bin/copy link to /usr/bin/tool"
        );
    }

    fn tree() -> Package {
        package(
            &[
                ("Package", "p"),
                ("Version", "1.2.3"),
                ("Architecture", "all"),
            ],
            &[
                ("/etc", entry("directory", 0o755)),
                ("/etc/x", entry("directory", 0o755)),
                ("/etc/x/deep", entry("directory", 0o755)),
                ("/etc/x/deep/data.txt", entry("file", 0o644)),
                ("/etc/tree", entry("directory", 0o755)),
                ("/etc/tree/one.txt", entry("file", 0o644)),
            ],
        )
    }

    fn files(text: &str) -> Vec<&str> {
        text.lines()
            .skip_while(|line| *line != "Files:")
            .skip(1)
            .collect()
    }

    #[test]
    fn an_omitted_file_takes_its_empty_directories_with_it() {
        let options = Options {
            omit: BTreeSet::from(["/etc/x/deep/data.txt".to_string()]),
            ..Options::default()
        };
        assert_eq!(
            files(&text(&tree(), &options)),
            [
                "drwxr-xr-x root/root /",
                "drwxr-xr-x root/root /etc/",
                "drwxr-xr-x root/root /etc/tree/",
                "-rw-r--r-- root/root /etc/tree/one.txt",
            ]
        );
    }

    #[test]
    fn an_omitted_path_that_is_not_in_the_package_changes_nothing() {
        let options = Options {
            omit: BTreeSet::from(["/etc/absent".to_string(), "/etc/x".to_string()]),
            ..Options::default()
        };
        assert_eq!(text(&tree(), &options), text(&tree(), &Options::default()));
    }

    #[test]
    fn a_mask_applies_after_the_version_and_a_first_mask_before_it() {
        let package = package(
            &[
                ("Package", "p"),
                ("Version", "1.2.3"),
                ("Architecture", "all"),
                ("Depends", "mina-y (= 1.2.3)"),
            ],
            &[("/etc-1.2", entry("file", 0o644))],
        );

        // The version is already a label, so a part of it is not found in the
        // fields. It is found in the path.
        let options = Options {
            masks: vec![
                ("1.2".to_string(), "@TAG@".to_string()),
                (String::new(), "@EMPTY@".to_string()),
            ],
            ..Options::default()
        };
        let out = text(&package, &options);
        assert!(out.contains("Version: @VERSION@\n"), "{}", out);
        assert!(out.contains("Depends: mina-y (= @VERSION@)\n"), "{}", out);
        assert!(out.contains(" /etc-@TAG@\n"), "{}", out);
        assert!(!out.contains("@EMPTY@"), "{}", out);

        let options = Options {
            masks_first: vec![("mina-y (= 1.2.3)".to_string(), "mina-y (= @Y@)".to_string())],
            ..Options::default()
        };
        let out = text(&package, &options);
        assert!(out.contains("Depends: mina-y (= @Y@)\n"), "{}", out);
        assert!(out.contains(" /etc-1.2\n"), "{}", out);
    }

    #[test]
    fn an_option_with_one_value_is_refused() {
        assert!(pairs("--mask", &["text".to_string()]).is_err());
        assert_eq!(
            pairs("--mask", &["a".to_string(), "b".to_string()]).unwrap(),
            [("a".to_string(), "b".to_string())]
        );
    }
}
