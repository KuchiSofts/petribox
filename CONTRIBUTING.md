# Contributing to Petribox

Thanks for helping. This page covers building, testing and sending a
change. Questions are welcome in
[Discussions](https://github.com/KuchiSofts/petribox/discussions).

## Build from source

Petribox is written in Rust. `rust-toolchain.toml` pins the compiler
version, and `rustup` installs it the first time you build.

```sh
git clone https://github.com/KuchiSofts/petribox
cd petribox
cargo build --release
```

The command is `target/release/petri.exe`. Running sandboxes needs
Windows 11 with the Windows Hypervisor Platform feature; `petri setup`
checks this and tells you what is missing.

## Before you send a change

Run these from the repository root. CI runs the same steps, so a change
that passes here should pass there.

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo xtask privacy-check
```

`cargo xtask privacy-check` looks for your user name, home folder and
email address in the files git tracks. Fix anything it finds before you
commit.

### Tests that start real virtual machines

Some tests start real sandboxes and are skipped by default. They need
Windows 11 with the Windows Hypervisor Platform turned on, QEMU installed
by `petri setup`, and a built Ubuntu image (`petri image build ubuntu`).
Run them one at a time:

```sh
cargo test -p petribox-cli --test real_vm -- --ignored --test-threads 1
```

They take about four minutes. Please run them when you change the engine,
the image recipe or the supervisor.

## How we work

- Fix a bug by first writing a test that fails because of it, then make
  it pass.
- Keep one change per pull request. A fix and an unrelated cleanup are two
  pull requests.
- Commit messages start with a type, the way the history does:
  `feat:`, `fix:`, `docs:`, `test:`, `perf:`, `chore:`. Write the summary
  in the present tense and explain the reason in the body.
- Public text (docs, messages, comments) is plain English.

## Operating systems and copyright

Never add an operating system image, ISO, disk file, vendor logo or other
vendor artwork to this repository, and never link to an unofficial copy.
Petribox downloads each guest system from its official source on the
user's own PC, checks it, and builds the image there. A pull request that
adds a new guest system has to follow the same rule, and has to respect
the system's license: an OS whose license does not allow it on a given
host is not offered on that host.

## Security issues

Please do not open a public issue for a security problem. See
[SECURITY.md](SECURITY.md) for how to report it privately.

## Code of conduct

Everyone taking part is expected to follow the
[code of conduct](CODE_OF_CONDUCT.md).

## License

Petribox is licensed under either the [MIT license](LICENSE-MIT) or the
[Apache License 2.0](LICENSE-APACHE), at your option. Unless you say
otherwise, any contribution you submit for inclusion is licensed the same
way, without additional terms or conditions.
