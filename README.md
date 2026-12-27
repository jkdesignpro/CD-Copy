# CD Copy

A Mac app for saving old CDs to an SSD and being sure the copy is good.

Put a disc in and type a name. The app then:

1. Makes a folder with that name and copies everything on the disc into it.
2. Reads the whole disc a second time and compares it with the copy.
3. Says **Passed** and ejects the disc, or lists every file with a problem.

Unreadable spots are tried several times. If some files still fail, clean the
disc and retry just those files. Each CD also gets a report in a `CD reports`
folder, with a SHA-256 fingerprint for every checked file.

It handles discs with files on them. It does not copy music CDs.

## Install

**Ready-made (Apple Silicon Macs):** open the Actions tab, pick the latest
successful "Mac app" run and download "CD Copy for Mac". The app isn't signed
with a paid Apple account, so the first time you open it, go to System Settings
> Privacy & Security and click Open Anyway.

**Build it yourself:** with Rust and Apple's command line tools installed, run:

```bash
bash install.sh
```

## Where things are

- `src/engine.rs`: copying, checking and reports
- `src/engine_tests.rs`: tests, including simulated scratched discs
- `src/disc.rs`: finding and ejecting discs
- `src/main.rs`: the window

Run the tests with `cargo test`.
