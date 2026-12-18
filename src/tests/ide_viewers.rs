use super::*;
use crate::ide::image_decode::{decode_image_bytes, is_image_extension};
use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_file(name: &str, content: &[u8]) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "f-terminal-ide-viewers-{}-{id}",
        std::process::id()
    ));
    let _ = fs::create_dir_all(&dir);
    let path = dir.join(name);
    fs::write(&path, content).expect("write temp file");
    path
}

fn make_png_2x2() -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, 2, 2);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("png header");
        let pixels = [
            255, 0, 0, 255, // red
            0, 255, 0, 255, // green
            0, 0, 255, 255, // blue
            255, 255, 0, 128, // semi-transparent yellow
        ];
        writer.write_image_data(&pixels).expect("png data");
    }
    out
}

fn make_bmp_2x1_24bit() -> Vec<u8> {
    // 14-byte file header + 40-byte DIB header + 8-byte row (6 bytes BGR + 2 padding)
    let mut out = Vec::new();
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(54u32 + 8).to_le_bytes());
    out.extend_from_slice(&[0u8; 4]);
    out.extend_from_slice(&54u32.to_le_bytes());
    // BITMAPINFOHEADER
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&2i32.to_le_bytes());
    out.extend_from_slice(&1i32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&8u32.to_le_bytes());
    out.extend_from_slice(&[0u8; 16]);
    // BGR pixel 0 (red), pixel 1 (blue), 2 padding bytes
    out.extend_from_slice(&[0, 0, 255, 255, 0, 0, 0, 0]);
    out
}

fn make_qoi_2x1() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"qoif");
    out.extend_from_slice(&2u32.to_be_bytes());
    out.extend_from_slice(&1u32.to_be_bytes());
    out.push(4); // RGBA
    out.push(0); // sRGB
    // Full RGBA pixel 1: (10, 20, 30, 255)
    out.extend_from_slice(&[0xFF, 10, 20, 30, 255]);
    // Full RGBA pixel 2: (40, 50, 60, 200)
    out.extend_from_slice(&[0xFF, 40, 50, 60, 200]);
    // End marker
    out.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 1]);
    out
}

fn make_tga_2x1() -> Vec<u8> {
    let mut out = vec![0u8; 18];
    out[2] = 2; // uncompressed true-color
    out[12..14].copy_from_slice(&2u16.to_le_bytes());
    out[14..16].copy_from_slice(&1u16.to_le_bytes());
    out[16] = 24;
    out[17] = 0x20; // top-left origin
    // BGR pixels: red, green
    out.extend_from_slice(&[0, 0, 255, 0, 255, 0]);
    out
}

fn make_ico_wrapping_png(png_bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // ICO
    out.extend_from_slice(&1u16.to_le_bytes()); // 1 entry
    // Entry (16 bytes)
    out.push(2);
    out.push(2);
    out.push(0);
    out.push(0);
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&(png_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&22u32.to_le_bytes());
    out.extend_from_slice(png_bytes);
    out
}

fn make_gif_1x1() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"GIF89a");
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.push(0x80); // GCT present, size 2 entries
    out.push(0);
    out.push(0);
    // GCT: index 0 = red, index 1 = blue
    out.extend_from_slice(&[255, 0, 0, 0, 0, 255]);
    // Image descriptor
    out.push(0x2C);
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.push(0);
    // LZW min code size = 2: clear (4), index 0 (0), EOI (5) in 3-bit codes
    // bits LSB-first: 100 | 000 | 101 => byte0 = 0b01_000_100 = 0x44, byte1 = 0b0000000_1 = 0x01
    out.push(2);
    out.push(2); // sub-block length
    out.push(0x44);
    out.push(0x01);
    out.push(0); // block terminator
    out.push(0x3B); // trailer
    out
}

#[test]
fn decodes_png_bmp_qoi_tga_ppm_ico_gif_svg_and_webp_header() {
    let png_bytes = make_png_2x2();
    let decoded = decode_image_bytes(Path::new("a.png"), &png_bytes).expect("png");
    assert_eq!((decoded.width, decoded.height), (2, 2));
    let rgba = decoded.rgba.expect("png rgba");
    assert_eq!(&rgba[0..4], &[255, 0, 0, 255]);

    let bmp = decode_image_bytes(Path::new("a.bmp"), &make_bmp_2x1_24bit()).expect("bmp");
    assert_eq!((bmp.width, bmp.height), (2, 1));
    let bmp_px = bmp.rgba.expect("bmp rgba");
    assert_eq!(&bmp_px[0..4], &[255, 0, 0, 255]);
    assert_eq!(&bmp_px[4..8], &[0, 0, 255, 255]);

    let qoi = decode_image_bytes(Path::new("a.qoi"), &make_qoi_2x1()).expect("qoi");
    assert_eq!((qoi.width, qoi.height), (2, 1));
    let qoi_px = qoi.rgba.expect("qoi rgba");
    assert_eq!(&qoi_px[0..4], &[10, 20, 30, 255]);
    assert_eq!(&qoi_px[4..8], &[40, 50, 60, 200]);

    let tga = decode_image_bytes(Path::new("a.tga"), &make_tga_2x1()).expect("tga");
    assert_eq!((tga.width, tga.height), (2, 1));
    assert_eq!(&tga.rgba.expect("tga rgba")[0..4], &[255, 0, 0, 255]);

    let ppm_bytes = b"P6\n2 1\n255\n\xff\x00\x00\x00\xff\x00";
    let ppm = decode_image_bytes(Path::new("a.ppm"), ppm_bytes).expect("ppm");
    assert_eq!((ppm.width, ppm.height), (2, 1));
    assert_eq!(&ppm.rgba.expect("ppm rgba")[4..8], &[0, 255, 0, 255]);

    let ico =
        decode_image_bytes(Path::new("a.ico"), &make_ico_wrapping_png(&png_bytes)).expect("ico");
    assert_eq!((ico.width, ico.height), (2, 2));
    assert!(ico.rgba.is_some());

    let gif = decode_image_bytes(Path::new("a.gif"), &make_gif_1x1()).expect("gif");
    assert_eq!((gif.width, gif.height), (1, 1));
    assert_eq!(&gif.rgba.expect("gif rgba")[0..4], &[255, 0, 0, 255]);

    let svg = br##"<svg width="16" height="16"><rect x="2" y="2" width="12" height="12" fill="#00ff00"/><circle cx="8" cy="8" r="3" fill="#ff0000"/></svg>"##;
    let svg_dec = decode_image_bytes(Path::new("icon.svg"), svg).expect("svg");
    assert!(svg_dec.width >= 16 && svg_dec.height >= 16);
    assert!(svg_dec.rgba.is_some());

    // Minimal WebP VP8X header (100x50)
    let mut webp = Vec::new();
    webp.extend_from_slice(b"RIFF");
    webp.extend_from_slice(&26u32.to_le_bytes());
    webp.extend_from_slice(b"WEBP");
    webp.extend_from_slice(b"VP8X");
    webp.extend_from_slice(&10u32.to_le_bytes());
    webp.extend_from_slice(&[0u8; 4]);
    webp.extend_from_slice(&[99, 0, 0]); // width - 1 = 99
    webp.extend_from_slice(&[49, 0, 0]); // height - 1 = 49
    let webp_dec = decode_image_bytes(Path::new("pic.webp"), &webp).expect("webp");
    assert_eq!((webp_dec.width, webp_dec.height), (100, 50));

    assert!(is_image_extension(Path::new("photo.PNG")));
    assert!(is_image_extension(Path::new("vector.svg")));
    assert!(!is_image_extension(Path::new("main.rs")));
}

#[test]
fn parses_markdown_blocks_and_inline_spans() {
    let lines: Vec<String> = [
        "# Title",
        "",
        "Hello **world** with `code` and [link](https://example.com).",
        "",
        "- [x] Done task",
        "- [ ] Pending task",
        "> Quoted text",
        "",
        "| Name | Role |",
        "| ---- | ---- |",
        "| Ada  | Eng  |",
        "",
        "```rust",
        "fn main() {}",
        "```",
        "---",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();

    let blocks = parse_markdown(&lines, &Theme::foundry());
    assert!(matches!(blocks[0], MdBlock::Heading { level: 1, .. }));
    assert!(blocks.iter().any(|b| matches!(
        b,
        MdBlock::ListItem {
            checked: Some(true),
            ..
        }
    )));
    assert!(blocks.iter().any(|b| matches!(b, MdBlock::Blockquote(_))));
    assert!(blocks.iter().any(|b| matches!(
        b,
        MdBlock::Table { headers, rows } if headers.len() == 2 && rows.len() == 1
    )));
    assert!(blocks.iter().any(|b| matches!(
        b,
        MdBlock::CodeBlock { lang, lines, .. } if lang == "rust" && lines.len() == 1
    )));
    assert!(blocks.iter().any(|b| matches!(b, MdBlock::Rule)));

    let inline = parse_inline_md("a **b** `c` [d](https://x)");
    assert!(
        inline
            .iter()
            .any(|s| s.kind == MdSpanKind::Bold && s.text == "b")
    );
    assert!(
        inline
            .iter()
            .any(|s| s.kind == MdSpanKind::Code && s.text == "c")
    );
    assert!(
        inline
            .iter()
            .any(|s| s.kind == MdSpanKind::Link && s.text == "d")
    );
}

#[test]
fn parses_csv_and_tsv_rfc4180() {
    let csv_lines: Vec<String> = vec![
        "name,note,age".into(),
        "\"Doe, Jane\",\"She said \"\"hi\"\"\",30".into(),
        "Bob,plain,25".into(),
    ];
    let table = CsvTable::parse(Path::new("users.csv"), &csv_lines);
    assert_eq!(table.delimiter, ',');
    assert_eq!(table.headers, vec!["name", "note", "age"]);
    assert_eq!(table.rows.len(), 2);
    assert_eq!(table.rows[0][0], "Doe, Jane");
    assert_eq!(table.rows[0][1], "She said \"hi\"");

    let tsv_lines: Vec<String> = vec!["k\tv".into(), "a\t1".into()];
    let tsv = CsvTable::parse(Path::new("data.tsv"), &tsv_lines);
    assert_eq!(tsv.delimiter, '\t');
    assert_eq!(tsv.headers, vec!["k", "v"]);
    assert_eq!(tsv.rows[0], vec!["a", "1"]);
}

#[test]
fn inspects_formats_and_minifies_json() {
    let valid: Vec<String> = vec![r#"{"b": [1, 2], "a": true}"#.into()];
    let info = JsonInspection::analyze(&valid);
    assert!(info.valid);
    assert!(info.error.is_none());
    assert!(info.node_count >= 5);
    assert!(info.pretty_lines.len() >= 5);

    let mini = JsonInspection::format_minify(&valid).expect("minify");
    assert!(!mini.contains('\n'));
    let pretty = JsonInspection::format_pretty(&[mini]).expect("pretty");
    assert!(pretty.contains('\n'));

    let broken: Vec<String> = vec!["{".into(), "  \"x\": }".into()];
    let bad = JsonInspection::analyze(&broken);
    assert!(!bad.valid);
    let (line, col, _msg) = bad.error.expect("json error location");
    assert_eq!(line, 2);
    assert!(col >= 1);
}

#[test]
fn large_file_viewer_streams_lines_without_full_load() {
    let mut buf = Vec::new();
    for i in 1..=1500 {
        writeln!(&mut buf, "line-{i:04}: payload data").expect("write");
    }
    let path = temp_file("big.log", &buf);
    let mut viewer = LargeFileViewer::open(&path).expect("open large viewer");
    assert_eq!(viewer.line_count(), 1500);
    let slice = viewer.read_visible_lines(999, 5);
    assert_eq!(slice.len(), 5);
    assert!(slice[0].starts_with("line-1000:"));
    assert!(slice[4].starts_with("line-1004:"));
    viewer.goto_line(500);
    assert_eq!(viewer.scroll_row, 499);
}

#[test]
fn hex_viewer_and_file_classification() {
    assert_eq!(detect_binary_magic(b"%PDF-1.7"), "PDF Document");
    assert_eq!(detect_binary_magic(b"PK\x03\x04rest"), "ZIP / Archive");
    assert_eq!(detect_binary_magic(b"\x7fELF\x02"), "ELF Executable");
    assert_eq!(
        detect_binary_magic(b"\x00asm\x01\x00\x00\x00"),
        "WebAssembly (WASM)"
    );

    let row = format_hex_row(0x10, b"ABC\x00\xff");
    assert!(row.starts_with("00000010"));
    assert!(row.contains("41 42 43 00 ff"));
    assert!(row.contains("|ABC..|"));

    let bin_path = temp_file(
        "blob.bin",
        &[0x7f, b'E', b'L', b'F', 0, 1, 2, 3, 4, 5, 6, 7],
    );
    assert_eq!(classify_file_for_ide(&bin_path), OpenFileKind::BinaryHex);
    let hex = HexViewer::open(&bin_path).expect("open hex");
    assert_eq!(hex.total_rows(), 1);
    assert_eq!(hex.read_rows(0, 4).len(), 1);

    let png_path = temp_file("img.png", &make_png_2x2());
    assert_eq!(classify_file_for_ide(&png_path), OpenFileKind::Image);
    assert_eq!(
        structured_preview_for(Path::new("README.md")),
        Some(StructuredPreviewKind::Markdown)
    );
    assert_eq!(
        structured_preview_for(Path::new("metrics.csv")),
        Some(StructuredPreviewKind::CsvTable)
    );
    assert_eq!(
        structured_preview_for(Path::new("package.json")),
        Some(StructuredPreviewKind::Json)
    );
}
