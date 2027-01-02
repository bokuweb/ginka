//! Render only SVGs built by the local markup editor, with embedded images.
use resvg::{tiny_skia, usvg};

/// Keep the original viewport proportions and enough pixels for small labels.
pub(crate) fn png(svg: &str) -> Result<Vec<u8>, String> {
    let mut options = usvg::Options::default();
    options.image_href_resolver.resolve_string = Box::new(|_, _| None);
    if svg.contains("<text") {
        options.fontdb_mut().load_system_fonts();
        options.fontdb_mut().set_sans_serif_family("Helvetica");
    }
    let tree = usvg::Tree::from_str(svg, &options).map_err(|e| e.to_string())?;
    let (w, h) = (tree.size().width(), tree.size().height());
    let scale = (2048.0 / w.max(h)).min(3.);
    let mut pixmap = tiny_skia::Pixmap::new((w * scale).ceil() as u32, (h * scale).ceil() as u32)
        .ok_or_else(|| rust_i18n::t!("surface.browser.capture_failed").to_string())?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    pixmap.encode_png().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use ginka_ui::markup::{MarkupDocument, MarkupTool, Point, compose_svg};

    #[test]
    fn screenshot_and_marks_are_flattened_into_one_image() {
        let mut background = tiny_skia::Pixmap::new(20, 40).unwrap();
        background.fill(tiny_skia::Color::WHITE);
        let data =
            base64::engine::general_purpose::STANDARD.encode(background.encode_png().unwrap());
        let mut doc = MarkupDocument::default();
        doc.begin(MarkupTool::Pen, Point::new(2., 10.));
        doc.finish(Point::new(18., 10.));
        let svg = compose_svg(&format!("data:image/png;base64,{data}"), 20., 40., &doc).unwrap();
        let output = tiny_skia::Pixmap::decode_png(&png(&svg).unwrap()).unwrap();
        assert_eq!((output.width(), output.height()), (60, 120));
        assert_eq!(output.pixel(30, 90).unwrap().green(), 255);
        assert_eq!(output.pixel(30, 30).unwrap().green(), 0x4d);
    }
}
