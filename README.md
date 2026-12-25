<img src="assets/icon.svg" width="64" height="64" alt="">

# B-Reader

A small, fast reader for feeds, books, PDFs and comics, on Linux, iPhone and iPad.

## What it is

One program of about 9 MB that starts in a blink and draws its own window. It is written in Rust; on iOS a thin Swift shell puts it on the screen.

- **Feeds** come from your [FreshRSS](https://freshrss.org) server. Articles are kept for reading offline, and what you read, star or rename there shows up everywhere else.
- **Books** come from an OPDS catalog, such as [Calibre-Web](https://github.com/janeczku/calibre-web), or from files on your device.
- **Highlights, notes, bookmarks and positions** stay on the device, or follow you to your other ones through a [B-Reader Server](#server). On Linux they can be written out as Markdown.

It reads EPUB, MOBI and AZW3 without DRM, FB2, HTML, Markdown, plain text, PDF and XPS. Comics can be CBZ, CBR, CB7, CBT or folders of pictures. Fixed-layout EPUBs keep their page layout, except for tables, turned text, letter spacing, line drawings, list bullets and WOFF fonts. Books with DRM, KFX and DjVu are unsupported.

## Install

### Linux

Download the package from [Releases](https://github.com/Magneedo/b-reader/releases), unpack it and run:

```sh
./install.sh
```

It installs to `~/.local`; `PREFIX=/usr/local ./install.sh` installs elsewhere, and `./install.sh --uninstall` removes it again. Your library in `~/.local/share/xyz.brendynmarroquin.breader` stays.

B-Reader runs on Wayland and X11. It needs glibc 2.39 or later and uses libcurl, fontconfig and, for CBR, CB7 and CBT, libarchive. Screen readers such as Orca can use it.

### iPhone and iPad

Releases have an unsigned IPA for iOS 15 or later. Sign and install it with a tool such as [SideStore](https://sidestore.io).

### From source

You need Rust, a C compiler, make, libclang and Python. `scripts/package-linux.sh` builds the package into `dist/`; `cargo run --release` just runs the program. On a Mac with Xcode, `scripts/build-ios.sh` builds the IPA.

## Use

**Feeds.** Sign in with the final address of your FreshRSS server, user name and API password. FreshRSS has the password under Settings → Profile, and needs "Allow API access" turned on under Authentication. Open the menu of a feed to rename or move it, to unsubscribe, or to have the full text of its articles loaded from their pages.

**Library.** Enter the address of your OPDS catalog in Settings, or add files yourself. On Linux you can also pass them to the command: `b-reader book.epub`. On iOS, share or open a file with B-Reader; it keeps its own copy.

**Reading.** Tap the middle of a page for the controls, and the sides or swipe to turn it. Select text to highlight it, add a note, or look it up. *Look up* sends the selected words to Wiktionary and Wikipedia. Loading pictures and full articles also contacts the sites that host them.

**Keyboard.** Press `?` anywhere for the shortcuts of that page.

**Export.** In Settings on Linux, choose a folder to get one Markdown note for each book with highlights. B-Reader rewrites and removes only the notes it made, so keep your own beside them.

## Server

`server/` has a server of your own for the same books and feeds: one program with a web reader, OPDS, Kobo sync and the interfaces of FreshRSS. It takes over the data of Calibre-Web and FreshRSS, or starts empty. See [its README](server/README.md). Sign in to it in Settings, and feeds, books, places, highlights and favorites are the same on every device. The apps do not need it, and work without any server.

## Layout

| Path | Contents |
| --- | --- |
| `src/` | Everything the app does; `main.rs` is the Linux window |
| `src/ui/`, `src/app/` | The interface toolkit, and the pages and readers made with it |
| `ios/` | The Swift shell |
| `linux/` | Installer, desktop entry, and a smaller stand-in for one dependency |
| `assets/` | Icons, and MuPDF's character maps in a packed form |
| `scripts/` | Packaging for both systems |
| `server/` | The server, which builds on its own |

## Related

[brenTV](https://github.com/Magneedo/brenTV) plays live TV. [brenOS](https://github.com/Magneedo/brenOS) installs the desktop B-Reader is made for.

## License

GNU Affero General Public License, version 3 or later; see [LICENSE](LICENSE). Copyright (c) 2026 Brendyn Marroquin. PDFs are drawn by [MuPDF](https://mupdf.com). Settings → Licenses lists everything built in.
