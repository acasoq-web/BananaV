# egui-wgpu 0.36.2, with BananaV's changes

A copy of [egui-wgpu](https://github.com/emilk/egui/tree/main/crates/egui-wgpu)
0.36.2 (MIT or Apache-2.0, see `LICENSE-MIT`), used through
`[patch.crates-io]` in the workspace's `Cargo.toml`. BananaV changed:

- `Renderer`: where the device has `Features::DUAL_SOURCE_BLENDING`, a second
  pipeline (`egui_lcd.wgsl`, appended to `egui.wgsl`) that blends each colour
  channel by its own coverage. `render` uses it for the meshes of the font
  atlas (`TextureId::Managed(0)`) while `epaint::text::lcd::enabled()`; the
  atlas's white pixel (rectangles, lines) gives the same result as the
  normal pipeline. Everything else is drawn as before.
