//! Mermaid diagrams (```` ```mermaid ```` blocks in descriptions and comments) drawn as PNG,
//! natively: no browser, no network. GitHub draws them in an iframe its API doesn't give us.
use std::sync::OnceLock;

use merman::svg::export::{bundled_font_data, NativeFontContext, NativeFontOptions, RasterOptions};
use merman::{MermaidConfig, OperationControl, PngRequest, Renderer, SvgRequest};

/// A diagram drawn: PNG bytes at `scale` times its own size, and that size (CSS pixels).
pub struct Diagram {
    pub png: Vec<u8>,
    pub width: f32,
    pub height: f32,
}

/// Draws `source` with Mermaid's own theme for a light or a dark window (as GitHub does), on a
/// transparent canvas (Mermaid's dark theme would fill it grey): it takes the colour of what's
/// behind it. Err: Mermaid's reason (a syntax error, an unknown diagram type, too big).
pub fn render_png(source: &str, dark: bool, scale: f32) -> Result<Diagram, String> {
    static LIGHT: OnceLock<Result<Renderer, String>> = OnceLock::new();
    static DARK: OnceLock<Result<Renderer, String>> = OnceLock::new();
    let renderer = if dark { &DARK } else { &LIGHT }
        .get_or_init(|| renderer(dark))
        .as_ref()?;
    let request = PngRequest {
        svg: SvgRequest::default().with_background(merman::theme::Color::TRANSPARENT),
        options: RasterOptions::default().with_scale(scale).with_font_context(fonts()?.clone()),
    };
    let output = renderer
        .render_png_with(source, request, OperationControl::new())
        .map_err(|e| e.to_string())?;
    let png = output.bytes().to_vec();
    let (width, height) = png_size(&png).ok_or("the diagram came out empty")?;
    Ok(Diagram { png, width: width as f32 / scale, height: height as f32 / scale })
}

/// The system's fonts (Mermaid asks for Trebuchet MS, Verdana, Arial or any sans-serif face, as
/// a browser would find them), or a bundled face where there are none. Scanned once.
fn fonts() -> Result<&'static NativeFontContext, String> {
    static FONTS: OnceLock<Result<NativeFontContext, String>> = OnceLock::new();
    FONTS
        .get_or_init(|| {
            let control = OperationControl::new();
            NativeFontOptions::default()
                .with_system_fonts(true)
                .load(&control)
                .or_else(|_| NativeFontContext::from_font_bytes(bundled_font_data(), Default::default(), &control))
                .map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(Clone::clone)
}

fn renderer(dark: bool) -> Result<Renderer, String> {
    let theme = if dark { "dark" } else { "default" };
    Renderer::builder()
        .with_site_config(MermaidConfig::from_value(serde_json::json!({ "theme": theme })))
        .with_native_font_context(fonts()?.clone())
        .map_err(|e| e.to_string())?
        .build()
        .map_err(|e| e.to_string())
}

/// Width and height from the PNG's IHDR chunk.
fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    let ihdr = png.get(16..24)?;
    let width = u32::from_be_bytes(ihdr[0..4].try_into().ok()?);
    let height = u32::from_be_bytes(ihdr[4..8].try_into().ok()?);
    (width > 0 && height > 0).then_some((width, height))
}
