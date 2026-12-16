![Skullfeed](../assets/brand/banner.svg)

# Design handoff

Start with the [implementation plan](plan.md). Check the [Real Disunity PR backlog](rd-prs.md) before adding shared UI or platform behavior.

- [Native architecture and ownership](architecture.md)
- [Product design, editorial rules and storage contract](design.md)
- [Brand and assets](BRAND.md)

Open [prototype.html](prototype.html) locally from the checkout. The prototype uses six short illustrative excerpts and reads its fonts and artwork from [assets](../assets/). No server or model is required. Browser storage holds demo state when permitted.

## Mobile

![Deck, worked example, history and saved items](../assets/mockups/mobile.png)

## Desktop

![Edition rail and reading view](../assets/mockups/desktop.png)

## First validation

1. Tap the first card and scroll. Going back should leave it queued.
2. Swipe up and confirm Library shows an unread saved card. Undo should restore the card.
3. Swipe left and recover the skipped card from History. Swipe right on a fresh card and check the deeper section without creating a bookmark.
4. Reload to verify persistence where supported. Export the [sample Markdown](sample-edition.md).
5. On desktop, try Enter, Escape and the left, up and right arrow keys.

## Verification harnesses

One entry point drives every gate; evidence always goes to a fresh `--output` directory and missing tools fail, never skip.

| Command | Gate |
|---|---|
| `cargo xtask check` | fmt + strict Clippy |
| `cargo xtask build` / `cargo xtask test` | workspace build and tests (`test` requires `VK_DRIVER_FILES`) |
| `cargo xtask python-tests` | `tools/` unittest suite |
| `cargo xtask window --output DIR` | Xvfb window harness with injected pointer/keyboard input |
| `cargo xtask emulator --apk PATH.apk --component PACKAGE/ACTIVITY --output DIR` | headless Android emulator gate |
| `cargo xtask ci --output NEW_DIR` | python-tests → check → test → offscreen → window |

For desktop builds install the ALSA development package (`libasound2-dev` on Ubuntu), use Git SSH access for the pinned RD dependency and set `CARGO_NET_GIT_FETCH_WITH_CLI=true`. Run `cargo xtask build` before the window test. Set `VK_DRIVER_FILES=/usr/share/vulkan/icd.d/lvp_icd.json` for the Linux gate. Install `xvfb`, `xdotool`, `x11-apps` and `tesseract-ocr`. The window harness runs keyboard scenarios on an isolated X server, checks screenshots and SQLite events, then restarts the reader with the same temporary store. It also checks pointer activation of Undo and Open. Android touch is separate. `cargo xtask offscreen --output NEW_DIR` captures the Deck, Reader and compact Reader as PPM files from the windowless RD host.

Run `cargo run -p skullfeed` to open the bundled edition. Set `SKULLFEED_DATA_DIR` to choose a private data directory, or `SKULLFEED_IMPORT` to a Markdown edition path for import at launch. Use Enter to read, Right for More, Left to skip, Up to save, Escape to go back, U to undo, L for Library and H for History. In the reader, S toggles saved and R toggles read. Unsupported blocks retain their original bytes in the store.

The Android harness requires `ANDROID_HOME`, `ANDROID_AVD_HOME` and the dedicated `skullfeed` AVD.

Use `skullfeed --import FILE` or `skullfeed --inbox DIR` for a one-shot local import. `skullfeed --export FILE` exports the latest edition without overwriting an existing file.
