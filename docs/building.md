# Building releases

`./build.sh` builds `dexd` and `dex-cli` as single programs that need nothing installed:

| Platform | File | Notes |
|---|---|---|
| Linux x86_64 | `dexd-<version>-linux-x86_64` | static musl: runs on any distribution, any kernel from the last decade |
| Windows x86_64 | `dexd-<version>-windows-x86_64.exe` | Windows 10 or later; uses only DLLs that ship with Windows |

Each run raises the version by 0.0.1 (`0.1.0` becomes `0.1.1`; `0.1.9` becomes `0.1.10`), runs the tests, builds both platforms and puts everything in `dist/<version>/` with `SHA256SUMS` and `BUILD-INFO.txt`. If anything fails, `Cargo.toml` and `Cargo.lock` are put back, so a failed build uses no version.

```
./build.sh                 # bump, test, build both
./build.sh --no-bump       # rebuild the current version
./build.sh --skip-tests    # faster, for a trial build
./build.sh --only linux    # or: --only windows
```

## What it needs
`rustup` (the two targets are added automatically) and `zig`, used as the C compiler and linker for both targets, so no mingw or musl packages are needed. `tools/zig/` holds the small wrappers that translate between rustc's and zig's idea of the link line (zig's own start files for musl; zig's libunwind instead of libgcc; its Windows import-library tool). If a Rust or zig upgrade breaks the link, the error shows up here first.

## What it checks
- Linux programs are statically linked and report the new version.
- Windows programs are 64-bit PE files whose imports are all Windows system DLLs (so no runtime to install alongside).
- With `wine` installed, the Windows `dexd --version` is run as well.

## Known limits
- The Windows programs have been built and inspected but not run on Windows yet. Try `dexd.exe --network regtest --datadir <folder>` on a real Windows 10 or 11 machine before trusting a release.
- On Windows, a newly created data folder is locked to the current user with `icacls` (inherited by the wallet and other files inside). If that fails, dexd refuses to start. This has not yet been run on a real Windows machine.
- No code signing: Windows SmartScreen will warn about an unsigned program the first time.
- macOS and Linux on ARM are not built yet.
