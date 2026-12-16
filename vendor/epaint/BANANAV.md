# epaint 0.36.2, with BananaV's changes

A copy of [epaint](https://github.com/emilk/egui/tree/main/crates/epaint)
0.36.2 (MIT or Apache-2.0, see `LICENSE-MIT`), used through
`[patch.crates-io]` in the workspace's `Cargo.toml`. BananaV changed:

- `text::lcd` (new) and `text::font::allocate_glyph_uncached`: when
  `lcd::set_enabled(true)` was called before the first frame, a glyph is
  drawn three times as wide, and each pixel's red, green and blue get their
  own coverage through FreeType's default five-tap filter (ClearType-style
  text), with one more pixel of room on each side. Off (the default), the
  glyphs are egui's own. Only a renderer that blends each channel by its own
  coverage may draw the atlas then: see `vendor/egui-wgpu`.
