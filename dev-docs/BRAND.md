# SKULLFEED
Doomscroll productively.

A yellow download arrow slots into a curious skull with round nerd glasses. The mascot holds a book. Use the head alone for small sizes. Use the symbol alone for launchers and the horizontal logo in navigation. Reserve the tagline for launch screens, promotional art and the desktop edition rail. Keep the reading surface quiet.

## Vector assets
The brand folder includes a custom outlined wordmark, standalone mark, horizontal logo, tagline lockup and stacked version. All are scalable paths with transparent backgrounds. Dark and light refer to the intended background. Black and white name the actual ink. Leave at least one arrow shaft width clear around the logo. Use the mark below 128 px of available horizontal space. No font dependency for logos.

## Implementation
- The square launcher uses a charcoal background. Let each OS mask it. The Android foreground SVG is a separate design source. Convert to VectorDrawable and pair with #131415. No Android project is bundled.
- For small controls use the icons folder. Recolor currentColor to the intended UI ink before rasterizing. The six numbered art SVGs follow fixture order. Rasterize once at device resolution, retaining the centered crop.
- Colors are sRGB. Charcoal #131415, surface #222325, bone #F5F1E4, secondary text #BCBCB8, signal yellow #F8E633. Yellow indicates the main action. Pair every color cue with text or shape.
- Barlow Condensed Bold for compact headings, Lora Regular for editorial titles and paragraphs, DM Sans Regular and Bold for controls. Bundled typefaces include OFL notices. The wordmark uses custom drawn shapes.
- Open dev-docs/prototype.html inside a local checkout so its relative asset URLs resolve. Demo state uses the skullfeed_public_demo15 key. Mockups illustrate sample interactions.
