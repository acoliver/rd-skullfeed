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
