# Nova's COLRv1 patch to FemtoVG

Vendored from the crates.io `femtovg` **0.28.0** package, the version Slint 1.19
uses. Published archive SHA-256:
`bdd6dfbb6f827356c8a284b9b7ab83828d6d630fe5457aa59f56092ee49f407a`. License files
and source notices are retained. The book, the GPU integration tests, the
lockfile and their manifest entries are left out.

The optional `colrv1` feature paints COLRv1 vector emoji (Nova's bundled Noto
Color Emoji) on desktop. It is commit `dcbc52d` of the `misobarisic/femtovg` fork,
which was based on 0.27, ported to 0.28. The fork's other commit, a shared-borrow
fix, is part of 0.28.

- `src/text/colr.rs` rasterizes paint graphs with Skrifa and tiny-skia, including
  variations, clips, gradients and composite layers.
- `src/text/font.rs` tells COLRv1 glyphs apart.
- `src/text.rs` puts them into the color glyph atlas and adds the text colour to
  their cache key. `src/lib.rs` passes that colour and treats them as image glyphs.
- `tests/fixtures/colrv1/` holds independent Skia references and their license.

0.28 no longer accepts a glyph cell as tall as an atlas texture, so the largest
COLRv1 glyph follows its `MAX_GLYPH_SIDE`.

The unit tests in `src/` also read fonts from upstream's `examples/assets/`, which
the published package leaves out. Copy that folder from the FemtoVG repository
beside `src/` to run `cargo test --lib --features colrv1` here.

On a Slint upgrade, check which FemtoVG version its renderer uses and port this
feature, or drop it once upstream paints COLRv1.
