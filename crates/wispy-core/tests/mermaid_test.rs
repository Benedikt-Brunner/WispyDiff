use wispy_core::mermaid::render_png;

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

#[test]
fn a_diagram_is_drawn_at_the_scale_asked_for_in_either_theme() {
    let source = "flowchart TD\n  A[Start] --> B{Ok?}\n  B -->|yes| C[Ship]\n";
    let light = render_png(source, false, 2.).unwrap();
    assert!(light.png.starts_with(PNG_SIGNATURE));
    assert!(light.width > 50. && light.height > 100., "taller than wide: {}×{}", light.width, light.height);
    assert!(light.height > light.width);
    let dark = render_png(source, true, 2.).unwrap();
    assert_eq!((dark.width, dark.height), (light.width, light.height), "the theme changes colours, not the layout");
    assert_ne!(dark.png, light.png);
    // Transparent around the drawing in either theme (Mermaid's dark one would fill it grey).
    for diagram in [&light, &dark] {
        assert_eq!(corner_alpha(&diagram.png), 0);
    }
    let small = render_png(source, false, 1.).unwrap();
    assert_eq!((small.width, small.height), (light.width, light.height), "sizes are the diagram's own, whatever the scale");
    assert!(small.png.len() < light.png.len());
}

#[test]
fn other_diagram_types_are_drawn_too() {
    for source in [
        "sequenceDiagram\n  App->>GitHub: fetch\n  GitHub-->>App: body\n",
        "pie title Pets\n  \"Dogs\" : 3\n  \"Cats\" : 2\n",
        "classDiagram\n  Animal <|-- Duck\n",
        "stateDiagram-v2\n  [*] --> Open\n  Open --> Merged\n",
    ] {
        let diagram = render_png(source, false, 1.).unwrap_or_else(|e| panic!("{source}: {e}"));
        assert!(diagram.png.starts_with(PNG_SIGNATURE), "{source}");
    }
}

#[test]
fn a_broken_diagram_says_why() {
    let error = render_png("flowchart TD\n  A -->\n", false, 2.).err().expect("a syntax error");
    assert!(error.contains("parse error"), "{error}");
    assert!(render_png("not a diagram at all", false, 2.).is_err());
}

/// The alpha of the top-left pixel, from the image's first row (8-bit RGBA PNG).
fn corner_alpha(png: &[u8]) -> u8 {
    let image = image::load_from_memory(png).unwrap().to_rgba8();
    image.get_pixel(0, 0).0[3]
}
