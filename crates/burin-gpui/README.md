# burin-gpui (proof of concept)

Burin's front end rewritten in [GPUI](https://gpui.rs) instead of React in a
Tauri webview. `burin-core` and `burin-writer` are shared unchanged; the
elevation code (`src-tauri/src/elevate.rs`) is included verbatim.

```sh
rustup toolchain install 1.100.1                     # GPUI tracks the latest stable
cargo +1.100.1 build --release -p burin-gpui -p burin-writer
BURIN_WRITER=target/release/burin-writer target/release/burin-gpui

# Off-screen screenshots of every screen -> target/screenshots/*.png
cargo +1.100.1 test -p burin-gpui -- --include-ignored
```

| Tauri (`src/`, `src-tauri/`)            | GPUI (`crates/burin-gpui/`)                          |
|-----------------------------------------|------------------------------------------------------|
| `App.tsx` + components + `styles.css`   | `app.rs` (one view, Tailwind-like style methods)     |
| `invoke` / `emit` + serde over IPC      | direct `burin-core` types, `WeakEntity::update`      |
| `localStorage` settings                 | `$XDG_CONFIG_HOME/burin/settings.json`               |
| `<input>`                               | `text_input.rs`, adapted from GPUI's input example   |
| `tauri-plugin-dialog`                   | `cx.prompt_for_paths`, `window.prompt`               |
| Node, Vite, React, WebKitGTK            | none                                                 |

Known gaps: the file picker has no extension filter, X11 needs
`libxkbcommon-x11-devel` and `--features x11`, and there is no
accessibility tree yet.
