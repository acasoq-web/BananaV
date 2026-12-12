// BananaV: fragment shaders for the font atlas when it holds one coverage per
// colour channel (see `epaint::text::lcd`). Appended to egui.wgsl, after
// `enable dual_source_blending;`.

struct LcdOutput {
    // Premultiplied colour of each channel: text colour times its coverage.
    @location(0) @blend_src(0) color: vec4<f32>,
    // What each channel lets of the background through: one minus this.
    @location(0) @blend_src(1) coverage: vec4<f32>,
};

fn lcd_output(rgb_gamma: vec3<f32>, in: VertexOutput, tex: vec4<f32>, linear: bool) -> LcdOutput {
    var out: LcdOutput;
    var rgb = rgb_gamma;
    if linear {
        rgb = linear_from_gamma_rgb(rgb);
    }
    let alpha = in.color.a * tex.a;
    out.color = vec4<f32>(rgb, alpha);
    out.coverage = vec4<f32>(in.color.a * tex.rgb, alpha);
    return out;
}

@fragment
fn fs_lcd_gamma_framebuffer(in: VertexOutput) -> LcdOutput {
    let tex = sample_texture(in);
    return lcd_output(in.color.rgb * tex.rgb, in, tex, false);
}

@fragment
fn fs_lcd_linear_framebuffer(in: VertexOutput) -> LcdOutput {
    let tex = sample_texture(in);
    return lcd_output(in.color.rgb * tex.rgb, in, tex, true);
}
