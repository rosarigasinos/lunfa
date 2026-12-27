# Lunfa on Arch Linux: a local package

`PKGBUILD` builds Lunfa from git **on your own machine** and installs it with pacman, so
it updates and uninstalls like any package. It is **not on the AUR** and must not be
published anywhere: the AUR packages come with the first beta (`SPEC.md`, "Packaging").

It installs:

| File | What |
|---|---|
| `/usr/bin/lunfa` | the app (release build: Signal's **production** servers) |
| `/usr/bin/lunfa-cli` | the headless client (`lunfa-cli --diagnose`, `lunfa-cli link`, …) |
| `/usr/share/applications/io.github.rosarigasinos.Lunfa.desktop` | the launcher entry |
| `/usr/share/icons/hicolor/scalable/apps/io.github.rosarigasinos.Lunfa.svg` | the icon |
| `/usr/share/libalpm/hooks/lunfa-qt-rebuild.hook` | reminds you to rebuild after a Qt update |

## Install

Needs `rustup` (not Arch's `rust` package: the repo pins its toolchain in
`rust-toolchain.toml`) and `base-devel`.

```sh
cd ~/code/lunfa/packaging/arch
makepkg -si
```

`-s` installs the dependencies from the repos (Qt 6 with Quick, Multimedia and its FFmpeg
backend, SVG and Wayland, and Noto Color Emoji for emoji; protobuf, clang and cmake to build). The first build takes a
while (10 to 20 minutes); later ones reuse `src/`.

The package builds from GitHub's `main`. To build your own checkout instead (a branch you
are testing), change `source` in the PKGBUILD as its comment says.

## Update

```sh
cd ~/code/lunfa/packaging/arch
makepkg -sif
```

makepkg pulls the latest `main` into `src/lunfa` and rebuilds; `-f` replaces the
package already built. Your data (`~/.local/share/lunfa`) and keys are not touched.

## After a Qt update: rebuild

Lunfa's Qt binding (Qt Bridges) compiles against Qt's **private** headers, so a build
only works with the exact Qt it was built against. After a `pacman -Syu` that updates
`qt6-base` or `qt6-declarative`, pacman prints:

```
==> Qt was updated: rebuild Lunfa with 'cd ~/code/lunfa/packaging/arch && makepkg -sif'
```

Do that before starting Lunfa again. Until you do, it may refuse to start or crash.

## Uninstall

```sh
sudo pacman -R lunfa-desktop-git
```

Your data stays in `~/.local/share/lunfa` and your keys in the keyring. Delete them
yourself if you want them gone. Unlink the device on your phone too.

## Sway

The window's app id is `io.github.rosarigasinos.Lunfa`. To start Lunfa with Sway:

```
exec lunfa
```

The tray icon needs a StatusNotifier tray (waybar's `tray` module).
