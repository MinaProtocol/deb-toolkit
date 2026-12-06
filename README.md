# deb-toolkit

[![CI](https://github.com/MinaProtocol/deb-toolkit/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/MinaProtocol/deb-toolkit/actions/workflows/ci.yml)
[![Coverage Status](https://coveralls.io/repos/github/MinaProtocol/deb-toolkit/badge.svg?branch=main)](https://coveralls.io/github/MinaProtocol/deb-toolkit?branch=main)

A small Rust CLI for building, signing, and verifying Debian packages.

## CLI

```
deb-toolkit build         --build-dir … --output-dir … --package-name … --version … \
                          --codename …   [+ optional metadata]
deb-toolkit sign          --deb … --key …
deb-toolkit verify content --deb …  [+ optional metadata]
deb-toolkit verify signature <deb> [--key <path|url>]
deb-toolkit lookup sign-key <deb>
deb-toolkit session <verb> …          (transactional .deb modification)
deb-toolkit diff <old.deb> <new.deb>  (compare what two packages install)
deb-toolkit describe <deb>            (print what a package installs, without the values of one build)
```

Run `deb-toolkit <subcommand> --help` for the full flag list.

## Session subsystem

`deb-toolkit session` is a transactional `.deb` editor: extract a
package into a session directory, mutate its control fields or data
files, then repack into a fresh `.deb`. The original `.deb` is never
touched until you call `session save`.

```
session open <input.deb> <session-dir>
session save <session-dir> <output.deb> [--verify]
session read-field    <session-dir> <field>
session rename-package <session-dir> <new-name>
session replace-suite  <session-dir> <new-suite>
session reversion      <session-dir> <new-version>
session insert [-d]    <session-dir> <dest> <source>…
session remove         <session-dir> <pattern>
session move           <session-dir> <source> <destination>
session replace        <session-dir> <pattern> <replacement>
session apply          <session-dir> <plan.json>      (declarative mode)
```

The verbs are fine for interactive use. For CI-driven flows where the
transformation itself is a reviewed artifact, use the **JSON manifest
mode** via `session apply` — see
[`docs/session-manifest.md`](docs/session-manifest.md) for the schema
reference and [`examples/manifests/`](examples/manifests/) for worked
examples (including a complete variant-rebrand bundle).

## Diff

`deb-toolkit diff` compares two packages by what they install. Use it to prove
that a new build path gives the same package as the old one:

```
deb-toolkit diff old.deb new.deb
deb-toolkit diff old.deb new.deb --ignore-field Installed-Size --ignore-path '/usr/share/doc/*'
deb-toolkit diff old.deb new.deb --json
```

| Compared | Rule |
| --- | --- |
| Control fields | Field names are case-insensitive. `Depends`, `Pre-Depends`, `Recommends`, `Suggests`, `Enhances`, `Breaks`, `Conflicts`, `Replaces` and `Provides` compare as sets, so order and spacing do not matter |
| Control files | Byte compare. Text files show a unified diff |
| Installed paths | Type, SHA-256 of the content, link target, mode and owner. A missing owner name is not a difference when the numeric owner matches, because dpkg then uses the number |

- **Notes:** compression, signatures and the format version are shown, but they
  do not count as differences. They do not change what a user installs.
- **Timestamps:** two builds always differ in time. Use `--compare-mtime` to
  compare them.
- **The root entry:** the `./` tar entry is skipped, because no package installs
  it, and `session save` does not write it.

Exit status: `0` when the packages match, `1` when they differ, `2` on an error.
Packages are streamed and hashed, not extracted, so a large package needs no
disk space and little memory.

## Describe

`deb-toolkit describe` prints a package as text that is the same for each build
of the same source: the control fields, then the mode, owner and path of each
installed file. Keep the text in a file next to the build rules, and compare it
with the text of a new build. A difference then shows a change of the package
contents, and not a change of the version or of the build host.

```
deb-toolkit describe mina-logproc_1.2.3_amd64.deb
```

```
Package: mina-logproc
Version: @VERSION@
Architecture: any
Depends: tzdata
Shared-Libraries: computed
Description: Utility for processing mina-daemon log output
Files:
drwxr-xr-x root/root /
drwxr-xr-x root/root /usr/
drwxr-xr-x root/root /usr/local/
drwxr-xr-x root/root /usr/local/bin/
-rwxr-xr-x root/root /usr/local/bin/mina-logproc
```

| Printed | Rule |
| --- | --- |
| `Version` | Always `@VERSION@`. The version in a relation field, for example `Depends: mina-x (= 1.2.3)`, is also printed as `@VERSION@`. The description and the paths are not changed: use `--mask` for a version in a path |
| `Architecture` | `any`, unless the package has the architecture `all` |
| `Depends` | A dependency on a package that installs a shared library (a file with a name of the form `lib*.so` or `lib*.so.<number>`) is not printed, because the build host selects these dependencies. `Shared-Libraries: computed` shows that the package has such dependencies, and `Shared-Libraries: no` that it has none. `dpkg-query -L` gives the files of each dependency, so a dependency that is not installed on this system is printed |
| Other relations | `Pre-Depends`, `Recommends`, `Suggests`, `Provides`, `Replaces`, `Breaks` and `Conflicts`, in this order, when the package has them. Relations are printed as `dpkg-deb -f` prints them: `name (operator version)` |
| `Description` | Without blank lines, and without a line that starts with `Built from ` |
| `Files` | One line for each tar entry, as `tar -tv` prints the mode and the owner, sorted by path. A symbolic link shows ` -> target` |

Options:

- `--mask TEXT LABEL` prints each occurrence of `TEXT` as `LABEL`. Use it for a
  value that comes from the environment, for example a tag in a file name. An
  empty `TEXT` does nothing.
- `--mask-first TEXT LABEL` does the same in the control fields, before the
  version becomes `@VERSION@`. Use it for a `TEXT` that can contain the version.
- `--omit PATH` leaves out one installed path, and each directory that then
  contains nothing.
- `--dpkg-admindir DIR` reads another dpkg database than the database of this
  system.

Exit status: `0` when the text is printed, `1` on an error.

## Build

```
cargo build --release
./target/release/deb-toolkit --help
```

## Test

```
cargo test
```

Unit tests run anywhere. The two integration tests under `tests/` need
`fakeroot`, `dpkg-deb`, `debsigs`, `debsig-verify`, and `gpg` on PATH and
are skipped (with a printed note) on systems without them.

## Tools shelled out to

`fakeroot dpkg-deb`, `debsigs`, `debsig-verify`, `gpg` (tests), `curl`,
`dpkg-query` (`describe`, only for a package with `Depends`).

## Control fields

`build` writes `Package`, `Version`, `Architecture`, `Maintainer`, `Section`,
`Priority`, `Homepage`, `Installed-Size`, `Codename`, `License`, and
`Description` unconditionally, plus these when supplied: `Vendor`, `Origin`,
`Label`, `Authors`, `Source`, `Suite`, `Depends`, `Pre-Depends`, `Recommends`,
`Suggests`, `Conflicts`, `Replaces`, `Breaks`, `Provides`.

`Suite` is optional because it is a field of the Release file of a repository,
not of a package. A package that names its channel must be rewritten, with a
new checksum, each time it moves to another channel. Without the field, the
same `.deb` can be published to any channel unchanged.

The optional fields are omitted entirely when unset or empty, rather than
emitted with a blank value. Relationship fields are joined with `", "`.

When `Installed-Size` is unset or blank, `build` computes it from the build
directory, with the rule of `dpkg-gencontrol`: a file or symlink adds its size
rounded up to 1 KiB, and any other object adds 1 KiB. Unlike `dpkg-gencontrol`,
it does not count `DEBIAN`, because `DEBIAN` is not installed.

## Output file name

`build` writes `<output-dir>/<package>_<version>_<architecture>.deb`.
`verify content` accepts this name and the older
`<package>_<version>.deb`. When the name has an architecture, it must match
the `Architecture` field.

## License

Apache-2.0
