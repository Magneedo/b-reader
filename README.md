<img src="assets/icon.svg" width="64" height="64" alt="">

# B-Reader

Read feeds, books, PDFs, and comics in one native Linux and iOS app, with a Flutter interface and a Rust core.

Feeds sync with FreshRSS through its Google Reader API. The library browses and downloads an OPDS catalog such as Calibre-Web, and opens local files offline. Reading positions, highlights, notes, and bookmarks stay on each device.

## Install

On Linux, extract the package and run `./install.sh`. It installs under `~/.local`; use `PREFIX=/absolute/path ./install.sh` for another location. Remove it with `./install.sh --uninstall`. Your reading data stays in your application data directory. The installer registers B-Reader for ebooks, comics, PDF and XPS, so those files open in it unless you chose another default (`xdg-mime default`).

To build, install Rust 1.99.1, Flutter 3.44.4, a C/C++ compiler, libclang, CMake, Ninja, pkg-config, and GTK 3 development headers. Then run:

```sh
scripts/package-linux.sh
```

The package is written under `dist/`. You can also run `flutter/build/linux/x64/release/bundle/b-reader` directly.

The iOS workflow builds an unsigned device IPA. On macOS with Xcode, run `scripts/build-ios-rust.sh`, then `flutter build ios --release --no-codesign` from `flutter/`. Installation on an iPhone requires signing. Simulator builds and physical-device behavior have not been verified.

## Use

In Settings, enter your FreshRSS server, username, and API password. Enable API access in FreshRSS first. Enter your OPDS server address to sync the book catalog; optional credentials are supported.

Use **Add a feed** in the feed list to subscribe by a feed's or a website's address. Tap a feed's title (or press `e`) to rename it, move it to another category, load its full text, mark it read, or unsubscribe; these changes are made in FreshRSS. In an article, Space at the end goes on to the next one.

Signing out clears cached feed articles and pending feed changes, while keeping their annotations for export. Large catalogs may report a partial sync; entries already saved remain available.

Use **Library → Add files** to open local books, or pass a file to `b-reader /path/to/book.epub`. EPUB, DRM-free MOBI/AZW3, FB2, text, Markdown, and HTML use the reflowable reader. MuPDF handles PDF, XPS, and fixed-layout EPUB. CBZ, CBR, CB7, CBT, and image folders use the comic reader. Unusual ebook CSS may lose formatting. DRM, KFX, and DjVu are unsupported.

Press `?` for keyboard shortcuts. Use Space or arrow keys to turn pages, `/` to search, `s` for reading settings, `b` for a bookmark, and `m` for saved annotations. Mouse drags select text; touch swipes turn pages. Select an area to highlight or annotate comics and scanned PDFs. PDF and comic readers support single pages, spreads, vertical scroll, zoom, and right-to-left order.

Tap a highlight to change its color or note. **Look up** on selected text shows its Wiktionary definitions and Wikipedia summary; the selected text is sent to Wikimedia. A footnote opens in a sheet; after following a link or jumping from the contents, a search hit or the slider, **Back** (or Backspace) returns to where you were.

On iOS, books, PDFs and comics can also be opened in B-Reader from Files, Safari, Mail and other apps; B-Reader keeps its own copy.

On Linux, choose an export folder in Settings to write one Markdown note per annotated document. Exports include the title and a unique database identity; only this installation's marked export files are updated or removed. Choose a dedicated folder within your Vault if you edit your own notes separately. Feed text and downloaded books are available offline; article pictures use a disposable 512 MiB cache. Book annotations and positions do not sync across devices yet.

Ebook archives support up to 20,000 entries, 64 MiB per entry and 256 MiB expanded in total. Comic pictures support up to 64 MiB each; RAR, 7z and tar comics have a 1 GiB extraction limit. These bounds keep unusual files from exhausting memory or storage. Extracted comic caches are retained so another open reader can keep using them; you can clear the application's cache while it is closed.

| Path | Contents |
| --- | --- |
| `src/` | Rust storage, sync, parsers, and reader engines |
| `flutter/` | Native interface and asynchronous C FFI bridge |
| `scripts/` | Linux packaging and iOS Rust build |
| `packaging/` | Linux installer and desktop entry |

Related: [brenTV](https://github.com/Magneedo/brenTV).

## License

GNU Affero General Public License, version 3 or later; see [LICENSE](LICENSE). Copyright (c) 2026 Brendyn Marroquin. The page engine uses [MuPDF](https://mupdf.com/); Rust and Flutter dependencies retain their respective licenses. The RAR reader uses UnRAR, whose license forbids using its source to recreate RAR compression.
