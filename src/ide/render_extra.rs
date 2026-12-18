//! Dedicated rendering helpers for Agent IDE's specialized file viewers,
//! Git gutter bars, LSP diagnostics/hover/completions, overview ruler,
//! conflict banner, and Outline / Rename modals.

use crate::editor::Editor;
use crate::ide::git_gutter::{FileGutterDiff, GutterMark};
use crate::ide::lsp::{DiagnosticSeverity, LspCompletionItem, LspDiagnostic};
use crate::ide::symbols_extra::DocumentSymbol;
use crate::ide::viewers::{
    CsvTable, HexViewer, ImageViewerState, JsonInspection, LargeFileViewer, MdBlock, MdSpanKind,
    json_line_color,
};
use crate::ide_search::FileMatch;
use crate::layout::Rect;
use crate::render::CellMetrics;
use crate::render::quads::Quad;
use crate::render::scene::{ImageLayer, Label};
use crate::term::color::{Theme, to_linear};
use crate::term::frame::{Frame, Row, Run};
use crate::ui::{self, ButtonKind, ButtonSpec, Tokens};

// =========================================================================
// 1. Image Viewer
// =========================================================================

#[derive(Clone, Debug, Default)]
pub struct ImageToolbarLayout {
    pub btn_zoom_out: Rect,
    pub btn_zoom_reset: Rect,
    pub btn_zoom_in: Rect,
    pub btn_checker: Rect,
    pub btn_source: Rect,
    pub canvas: Rect,
}

#[allow(clippy::too_many_arguments)]
pub fn draw_image_viewer(
    viewer: &mut ImageViewerState,
    body: Rect,
    quads: &mut Vec<Quad>,
    labels: &mut Vec<Label>,
    images: &mut Vec<ImageLayer>,
    theme: &Theme,
    tokens: Tokens,
    scale: f32,
    cursor: (f32, f32),
    allow_source_toggle: bool,
) -> ImageToolbarLayout {
    let bar_h = ui::px(32.0, scale);
    let canvas = Rect::new(body.x, body.y, body.width, (body.height - bar_h).max(1.0));
    let bar = Rect::new(body.x, canvas.bottom(), body.width, bar_h);

    let mut layout = ImageToolbarLayout {
        canvas,
        ..Default::default()
    };

    // Canvas backdrop
    quads.push(Quad::new(
        canvas.x,
        canvas.y,
        canvas.width,
        canvas.height,
        to_linear(
            ui::mix(theme.background, theme.sidebar_background, 0.35),
            1.0,
        ),
    ));

    if let Some(rgba) = &viewer.decoded.rgba
        && viewer.decoded.width > 0
        && viewer.decoded.height > 0
    {
        let pad = ui::px(20.0, scale);
        let avail_w = (canvas.width - pad * 2.0).max(16.0);
        let avail_h = (canvas.height - pad * 2.0).max(16.0);
        let iw = viewer.decoded.width as f32;
        let ih = viewer.decoded.height as f32;

        if viewer.fit_to_window {
            let fit = (avail_w / iw).min(avail_h / ih).clamp(0.1, 1.0);
            viewer.zoom = fit;
        }
        let draw_w = (iw * viewer.zoom).max(1.0);
        let draw_h = (ih * viewer.zoom).max(1.0);
        let dx = canvas.x + (canvas.width - draw_w) * 0.5 + viewer.pan_x;
        let dy = canvas.y + (canvas.height - draw_h) * 0.5 + viewer.pan_y;
        let dst = Rect::new(dx, dy, draw_w, draw_h);

        // Clipped checkerboard behind transparent areas.
        if viewer.checkerboard {
            let cx0 = dst.x.max(canvas.x);
            let cy0 = dst.y.max(canvas.y);
            let cx1 = dst.right().min(canvas.right());
            let cy1 = dst.bottom().min(canvas.bottom());
            if cx1 > cx0 && cy1 > cy0 {
                let tile = ui::px(12.0, scale).max(6.0);
                let light = to_linear(ui::mix(theme.background, theme.foreground, 0.16), 1.0);
                let dark = to_linear(ui::mix(theme.background, theme.foreground, 0.08), 1.0);
                quads.push(Quad::new(cx0, cy0, cx1 - cx0, cy1 - cy0, dark));
                let cols = ((cx1 - cx0) / tile).ceil() as usize;
                let rows = ((cy1 - cy0) / tile).ceil() as usize;
                if cols * rows <= 1800 {
                    for r in 0..rows {
                        for c in 0..cols {
                            if (r + c) % 2 == 0 {
                                let tx = cx0 + c as f32 * tile;
                                let ty = cy0 + r as f32 * tile;
                                let tw = (cx1 - tx).min(tile);
                                let th = (cy1 - ty).min(tile);
                                quads.push(Quad::new(tx, ty, tw, th, light));
                            }
                        }
                    }
                }
            }
        }

        images.push(ImageLayer {
            id: viewer.texture_id,
            revision: viewer.revision,
            width: viewer.decoded.width,
            height: viewer.decoded.height,
            rgba: rgba.clone(),
            dst,
            clip: canvas,
            uv: [0.0, 0.0, 1.0, 1.0],
        });
    } else {
        let msg = viewer.decoded.note.clone().unwrap_or_else(|| {
            format!(
                "{} ({}×{})",
                viewer.decoded.format_label, viewer.decoded.width, viewer.decoded.height
            )
        });
        ui::empty_state(
            quads,
            labels,
            canvas,
            &viewer.decoded.format_label,
            &msg,
            theme,
            tokens,
        );
    }

    // Bottom info + zoom toolbar
    quads.push(Quad::new(
        bar.x,
        bar.y,
        bar.width,
        bar.height,
        to_linear(theme.sidebar_background, 1.0),
    ));
    quads.push(Quad::new(
        bar.x,
        bar.y,
        bar.width,
        1.0,
        to_linear(theme.border, 1.0),
    ));

    let btn_h = ui::px(22.0, scale);
    let btn_y = bar.y + ((bar.height - btn_h) * 0.5).max(0.0);
    let gap = ui::px(5.0, scale);
    let mut rx = bar.right() - ui::px(10.0, scale);

    if allow_source_toggle {
        let w = ui::px(60.0, scale);
        rx -= w;
        layout.btn_source = Rect::new(rx, btn_y, w, btn_h);
        rx -= gap;
    }
    let grid_w = ui::px(52.0, scale);
    rx -= grid_w;
    layout.btn_checker = Rect::new(rx, btn_y, grid_w, btn_h);
    rx -= gap;

    let z_w = ui::px(26.0, scale);
    rx -= z_w;
    layout.btn_zoom_in = Rect::new(rx, btn_y, z_w, btn_h);
    rx -= gap;

    let fit_w = ui::px(44.0, scale);
    rx -= fit_w;
    layout.btn_zoom_reset = Rect::new(rx, btn_y, fit_w, btn_h);
    rx -= gap;

    rx -= z_w;
    layout.btn_zoom_out = Rect::new(rx, btn_y, z_w, btn_h);

    let (cx, cy) = cursor;
    for (rect, label, active) in [
        (layout.btn_zoom_out, "−", false),
        (layout.btn_zoom_reset, "Fit", viewer.fit_to_window),
        (layout.btn_zoom_in, "+", false),
        (layout.btn_checker, "Grid", viewer.checkerboard),
    ] {
        ui::button(
            quads,
            labels,
            ButtonSpec {
                rect,
                label,
                kind: if active {
                    ButtonKind::Primary
                } else {
                    ButtonKind::Secondary
                },
                enabled: true,
                hovered: rect.contains(cx, cy),
                focused: false,
            },
            theme,
            tokens,
        );
    }
    if allow_source_toggle {
        ui::button(
            quads,
            labels,
            ButtonSpec {
                rect: layout.btn_source,
                label: "Source",
                kind: ButtonKind::Secondary,
                enabled: true,
                hovered: layout.btn_source.contains(cx, cy),
                focused: false,
            },
            theme,
            tokens,
        );
    }

    labels.push(Label {
        text: viewer.summary(),
        x: bar.x + ui::px(12.0, scale),
        y: bar.y + ((bar.height - tokens.caption) * 0.5).max(0.0),
        width: (layout.btn_zoom_out.x - bar.x - ui::px(20.0, scale)).max(1.0),
        font_size: tokens.caption,
        color: theme.sidebar_text_dim,
        bold: false,
    });

    layout
}

// =========================================================================
// 2. Markdown Preview
// =========================================================================

#[allow(clippy::too_many_arguments)]
pub fn draw_markdown_preview(
    blocks: &[MdBlock],
    body: Rect,
    scroll_px: f32,
    quads: &mut Vec<Quad>,
    labels: &mut Vec<Label>,
    theme: &Theme,
    tokens: Tokens,
    scale: f32,
) -> f32 {
    let pad = ui::px(20.0, scale);
    let content_w = (body.width - pad * 2.0 - ui::px(12.0, scale)).max(120.0);
    let x = body.x + pad;
    let mut y = body.y + pad - scroll_px;
    let clip_top = body.y;
    let clip_bottom = body.bottom();

    for block in blocks {
        match block {
            MdBlock::Heading { level, text } => {
                let sz = match level {
                    1 => tokens.title * 1.32,
                    2 => tokens.title * 1.12,
                    3 => tokens.body * 1.18,
                    _ => tokens.body * 1.04,
                };
                let lh = sz * 1.45;
                if y + lh >= clip_top && y <= clip_bottom {
                    labels.push(Label {
                        text: text.clone(),
                        x,
                        y,
                        width: content_w,
                        font_size: sz,
                        color: if *level <= 2 {
                            theme.accent
                        } else {
                            theme.foreground
                        },
                        bold: true,
                    });
                    if *level <= 2 {
                        quads.push(Quad::new(
                            x,
                            y + lh - ui::px(4.0, scale),
                            content_w,
                            1.0,
                            to_linear(theme.border, 0.7),
                        ));
                    }
                }
                y += lh + ui::px(8.0, scale);
            }
            MdBlock::Paragraph(spans) => {
                let combined: String = spans.iter().map(|s| s.text.as_str()).collect();
                let chars_per_line = (content_w / (tokens.body * 0.56)).floor().max(24.0) as usize;
                let wrapped = wrap_plain_text(&combined, chars_per_line);
                let lh = tokens.body * 1.48;
                let has_code_only = spans.len() == 1 && spans[0].kind == MdSpanKind::Code;
                let color = if has_code_only {
                    theme.ansi[2]
                } else {
                    theme.foreground
                };
                for line in wrapped {
                    if y + lh >= clip_top && y <= clip_bottom {
                        labels.push(Label {
                            text: line,
                            x,
                            y,
                            width: content_w,
                            font_size: tokens.body,
                            color,
                            bold: false,
                        });
                    }
                    y += lh;
                }
                y += ui::px(8.0, scale);
            }
            MdBlock::ListItem {
                indent,
                marker,
                checked,
                spans,
            } => {
                let ind_px = (*indent as f32) * ui::px(16.0, scale);
                let combined: String = spans.iter().map(|s| s.text.as_str()).collect();
                let lh = tokens.body * 1.45;
                if y + lh >= clip_top && y <= clip_bottom {
                    let marker_color = match checked {
                        Some(true) => theme.ansi[2],
                        Some(false) => theme.sidebar_text_dim,
                        None => theme.accent,
                    };
                    labels.push(Label {
                        text: marker.clone(),
                        x: x + ind_px,
                        y,
                        width: ui::px(22.0, scale),
                        font_size: tokens.body,
                        color: marker_color,
                        bold: true,
                    });
                    labels.push(Label {
                        text: combined,
                        x: x + ind_px + ui::px(22.0, scale),
                        y,
                        width: (content_w - ind_px - ui::px(22.0, scale)).max(40.0),
                        font_size: tokens.body,
                        color: theme.foreground,
                        bold: false,
                    });
                }
                y += lh + ui::px(2.0, scale);
            }
            MdBlock::Blockquote(text) => {
                let lh = tokens.body * 1.45;
                let h = lh + ui::px(8.0, scale);
                if y + h >= clip_top && y <= clip_bottom {
                    quads.push(Quad::new(
                        x,
                        y,
                        ui::px(3.0, scale),
                        h,
                        to_linear(theme.accent, 0.85),
                    ));
                    quads.push(Quad::new(
                        x + ui::px(3.0, scale),
                        y,
                        (content_w - ui::px(3.0, scale)).max(1.0),
                        h,
                        to_linear(theme.sidebar_background, 0.7),
                    ));
                    labels.push(Label {
                        text: text.clone(),
                        x: x + ui::px(12.0, scale),
                        y: y + ui::px(4.0, scale),
                        width: (content_w - ui::px(18.0, scale)).max(40.0),
                        font_size: tokens.body,
                        color: theme.sidebar_text_dim,
                        bold: false,
                    });
                }
                y += h + ui::px(8.0, scale);
            }
            MdBlock::CodeBlock {
                lang,
                lines,
                highlight,
            } => {
                let code_lh = tokens.small * 1.42;
                let header_h = if lang.is_empty() {
                    0.0
                } else {
                    ui::px(20.0, scale)
                };
                let block_h =
                    header_h + (lines.len().max(1) as f32) * code_lh + ui::px(14.0, scale);
                if y + block_h >= clip_top && y <= clip_bottom {
                    let cy0 = y.max(clip_top);
                    let cy1 = (y + block_h).min(clip_bottom);
                    if cy1 > cy0 {
                        quads.push(Quad::rounded(
                            x,
                            cy0,
                            content_w,
                            cy1 - cy0,
                            ui::px(6.0, scale),
                            to_linear(theme.sidebar_background, 1.0),
                        ));
                    }
                    if !lang.is_empty() && y + header_h >= clip_top && y <= clip_bottom {
                        labels.push(Label {
                            text: lang.clone(),
                            x: x + ui::px(10.0, scale),
                            y: y + ui::px(4.0, scale),
                            width: ui::px(140.0, scale),
                            font_size: tokens.caption,
                            color: theme.accent,
                            bold: true,
                        });
                    }
                    let mut ly = y + header_h + ui::px(6.0, scale);
                    for (idx, line) in lines.iter().enumerate() {
                        if ly + code_lh >= clip_top && ly <= clip_bottom {
                            let color = highlight
                                .get(idx)
                                .and_then(|s| s.first())
                                .map(|s| s.color)
                                .unwrap_or(theme.ansi[2]);
                            labels.push(Label {
                                text: line.clone(),
                                x: x + ui::px(10.0, scale),
                                y: ly,
                                width: (content_w - ui::px(20.0, scale)).max(40.0),
                                font_size: tokens.small,
                                color,
                                bold: false,
                            });
                        }
                        ly += code_lh;
                    }
                }
                y += block_h + ui::px(10.0, scale);
            }
            MdBlock::Table { headers, rows } => {
                let col_count = headers.len().max(1);
                let col_w = (content_w / col_count as f32).max(ui::px(60.0, scale));
                let row_h = ui::px(24.0, scale);
                if y + row_h >= clip_top && y <= clip_bottom {
                    quads.push(Quad::new(
                        x,
                        y,
                        content_w,
                        row_h,
                        to_linear(theme.sidebar_active, 0.9),
                    ));
                    for (c, h) in headers.iter().enumerate() {
                        labels.push(Label {
                            text: h.clone(),
                            x: x + c as f32 * col_w + ui::px(6.0, scale),
                            y: y + ui::px(4.0, scale),
                            width: (col_w - ui::px(10.0, scale)).max(12.0),
                            font_size: tokens.small,
                            color: theme.accent,
                            bold: true,
                        });
                    }
                }
                y += row_h;
                for (r_idx, row) in rows.iter().enumerate() {
                    if y + row_h >= clip_top && y <= clip_bottom {
                        if r_idx % 2 == 1 {
                            quads.push(Quad::new(
                                x,
                                y,
                                content_w,
                                row_h,
                                to_linear(theme.sidebar_background, 0.55),
                            ));
                        }
                        for (c, cell) in row.iter().enumerate().take(col_count) {
                            labels.push(Label {
                                text: cell.clone(),
                                x: x + c as f32 * col_w + ui::px(6.0, scale),
                                y: y + ui::px(4.0, scale),
                                width: (col_w - ui::px(10.0, scale)).max(12.0),
                                font_size: tokens.small,
                                color: theme.foreground,
                                bold: false,
                            });
                        }
                    }
                    y += row_h;
                }
                y += ui::px(10.0, scale);
            }
            MdBlock::Rule => {
                if y >= clip_top && y <= clip_bottom {
                    quads.push(Quad::new(
                        x,
                        y + ui::px(4.0, scale),
                        content_w,
                        1.0,
                        to_linear(theme.border, 1.0),
                    ));
                }
                y += ui::px(14.0, scale);
            }
        }
    }

    let total_height = (y + scroll_px - body.y + pad).max(body.height);
    if total_height > body.height {
        let track = Rect::new(
            body.right() - ui::px(7.0, scale),
            body.y + ui::px(4.0, scale),
            ui::px(5.0, scale),
            (body.height - ui::px(8.0, scale)).max(1.0),
        );
        ui::scrollbar(
            quads,
            track,
            scroll_px.max(0.0) as usize,
            total_height as usize,
            body.height as usize,
            theme,
            scale,
        );
    }
    (total_height - body.height).max(0.0)
}

fn wrap_plain_text(text: &str, max_chars: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        if !cur.is_empty() && cur.chars().count() + 1 + word.chars().count() > max_chars {
            lines.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(word);
    }
    if !cur.is_empty() || lines.is_empty() {
        lines.push(cur);
    }
    lines
}

// =========================================================================
// 3. CSV / TSV Table Viewer
// =========================================================================

#[allow(clippy::too_many_arguments)]
pub fn draw_csv_table(
    table: &CsvTable,
    body: Rect,
    scroll_row: usize,
    scroll_col: usize,
    quads: &mut Vec<Quad>,
    labels: &mut Vec<Label>,
    theme: &Theme,
    tokens: Tokens,
    scale: f32,
) {
    let row_h = ui::px(24.0, scale);
    let idx_w = ui::px(44.0, scale);
    let char_w = tokens.small * 0.62;
    let cell_pad = ui::px(8.0, scale);

    // Sticky header row
    let header_rect = Rect::new(body.x, body.y, body.width, row_h);
    quads.push(Quad::new(
        header_rect.x,
        header_rect.y,
        header_rect.width,
        header_rect.height,
        to_linear(theme.sidebar_active, 1.0),
    ));
    quads.push(Quad::new(
        header_rect.x,
        header_rect.bottom() - 1.0,
        header_rect.width,
        1.0,
        to_linear(theme.border, 1.0),
    ));

    let corner = match table.delimiter {
        '\t' => "TSV",
        ';' => "#;",
        _ => "#",
    };
    labels.push(Label {
        text: corner.to_owned(),
        x: body.x + ui::px(8.0, scale),
        y: header_rect.y + ((row_h - tokens.caption) * 0.5).max(0.0),
        width: idx_w - ui::px(10.0, scale),
        font_size: tokens.caption,
        color: theme.sidebar_text_dim,
        bold: true,
    });

    let mut col_rects: Vec<(usize, f32, f32)> = Vec::new();
    let mut cx = body.x + idx_w;
    for (c_idx, &w_chars) in table.col_widths.iter().enumerate().skip(scroll_col) {
        if cx >= body.right() - ui::px(10.0, scale) {
            break;
        }
        let cw = ((w_chars as f32) * char_w + cell_pad * 2.0)
            .clamp(ui::px(56.0, scale), ui::px(280.0, scale));
        let clipped_w = (body.right() - ui::px(10.0, scale) - cx).min(cw);
        if clipped_w <= ui::px(16.0, scale) {
            break;
        }
        col_rects.push((c_idx, cx, clipped_w));
        let h_text = table.headers.get(c_idx).map(String::as_str).unwrap_or("");
        labels.push(Label {
            text: h_text.to_owned(),
            x: cx + cell_pad,
            y: header_rect.y + ((row_h - tokens.small) * 0.5).max(0.0),
            width: (clipped_w - cell_pad * 2.0).max(8.0),
            font_size: tokens.small,
            color: theme.accent,
            bold: true,
        });
        quads.push(Quad::new(
            cx,
            body.y,
            1.0,
            body.height,
            to_linear(theme.border, 0.35),
        ));
        cx += cw;
    }

    // Data rows
    let data_top = header_rect.bottom();
    let vis_rows = ((body.bottom() - data_top) / row_h).floor().max(1.0) as usize;
    for (offset, row) in table
        .rows
        .iter()
        .enumerate()
        .skip(scroll_row)
        .take(vis_rows)
    {
        let ry = data_top + (offset - scroll_row) as f32 * row_h;
        if offset % 2 == 1 {
            quads.push(Quad::new(
                body.x,
                ry,
                body.width,
                row_h,
                to_linear(theme.sidebar_background, 0.45),
            ));
        }
        labels.push(Label {
            text: format!("{}", offset + 1),
            x: body.x + ui::px(8.0, scale),
            y: ry + ((row_h - tokens.caption) * 0.5).max(0.0),
            width: idx_w - ui::px(10.0, scale),
            font_size: tokens.caption,
            color: theme.sidebar_text_dim,
            bold: false,
        });
        for &(c_idx, col_x, col_w) in &col_rects {
            if let Some(cell) = row.get(c_idx)
                && !cell.is_empty()
            {
                labels.push(Label {
                    text: cell.clone(),
                    x: col_x + cell_pad,
                    y: ry + ((row_h - tokens.small) * 0.5).max(0.0),
                    width: (col_w - cell_pad * 2.0).max(8.0),
                    font_size: tokens.small,
                    color: theme.foreground,
                    bold: false,
                });
            }
        }
    }

    if table.rows.len() > vis_rows {
        let track = Rect::new(
            body.right() - ui::px(7.0, scale),
            data_top + ui::px(2.0, scale),
            ui::px(5.0, scale),
            (body.bottom() - data_top - ui::px(4.0, scale)).max(1.0),
        );
        ui::scrollbar(
            quads,
            track,
            scroll_row,
            table.rows.len(),
            vis_rows,
            theme,
            scale,
        );
    }
}

// =========================================================================
// 4. JSON Structured Preview & Validator
// =========================================================================

#[derive(Clone, Debug, Default)]
pub struct JsonBarLayout {
    pub btn_format: Rect,
    pub btn_minify: Rect,
}

#[allow(clippy::too_many_arguments)]
pub fn draw_json_preview(
    info: &JsonInspection,
    body: Rect,
    scroll_row: usize,
    quads: &mut Vec<Quad>,
    labels: &mut Vec<Label>,
    theme: &Theme,
    tokens: Tokens,
    scale: f32,
    cursor: (f32, f32),
) -> JsonBarLayout {
    let bar_h = ui::px(30.0, scale);
    let bar = Rect::new(body.x, body.y, body.width, bar_h);
    let content = Rect::new(
        body.x,
        bar.bottom(),
        body.width,
        (body.height - bar_h).max(1.0),
    );
    quads.push(Quad::new(
        bar.x,
        bar.y,
        bar.width,
        bar.height,
        to_linear(theme.sidebar_background, 1.0),
    ));
    quads.push(Quad::new(
        bar.x,
        bar.bottom() - 1.0,
        bar.width,
        1.0,
        to_linear(theme.border, 1.0),
    ));

    let btn_h = ui::px(22.0, scale);
    let btn_y = bar.y + ((bar_h - btn_h) * 0.5).max(0.0);
    let gap = ui::px(6.0, scale);
    let min_w = ui::px(56.0, scale);
    let fmt_w = ui::px(64.0, scale);
    let btn_minify = Rect::new(
        bar.right() - ui::px(10.0, scale) - min_w,
        btn_y,
        min_w,
        btn_h,
    );
    let btn_format = Rect::new(btn_minify.x - gap - fmt_w, btn_y, fmt_w, btn_h);

    let (cx, cy) = cursor;
    for (rect, label) in [(btn_format, "Format"), (btn_minify, "Minify")] {
        ui::button(
            quads,
            labels,
            ButtonSpec {
                rect,
                label,
                kind: ButtonKind::Secondary,
                enabled: info.valid,
                hovered: info.valid && rect.contains(cx, cy),
                focused: false,
            },
            theme,
            tokens,
        );
    }

    let (status_text, status_color) = if info.valid {
        (
            format!(
                "Valid JSON  ·  {} nodes  ·  {} formatted lines",
                info.node_count,
                info.pretty_lines.len()
            ),
            theme.ansi[2],
        )
    } else if let Some((line, col, ref msg)) = info.error {
        (
            format!("JSON Error at Ln {line}, Col {col}: {msg}"),
            theme.ansi[1],
        )
    } else {
        ("Invalid JSON".to_owned(), theme.ansi[1])
    };
    labels.push(Label {
        text: status_text,
        x: bar.x + ui::px(12.0, scale),
        y: bar.y + ((bar_h - tokens.caption) * 0.5).max(0.0),
        width: (btn_format.x - bar.x - ui::px(20.0, scale)).max(1.0),
        font_size: tokens.caption,
        color: status_color,
        bold: true,
    });

    if !info.valid {
        ui::empty_state(
            quads,
            labels,
            content,
            "Invalid JSON",
            info.error
                .as_ref()
                .map(|(_, _, m)| m.as_str())
                .unwrap_or("Switch to Source to fix syntax errors."),
            theme,
            tokens,
        );
        return JsonBarLayout {
            btn_format,
            btn_minify,
        };
    }

    let lh = tokens.small * 1.45;
    let vis = ((content.height - ui::px(12.0, scale)) / lh)
        .floor()
        .max(1.0) as usize;
    let mut y = content.y + ui::px(6.0, scale);
    for (idx, line) in info
        .pretty_lines
        .iter()
        .enumerate()
        .skip(scroll_row)
        .take(vis)
    {
        labels.push(Label {
            text: format!("{:>4}", idx + 1),
            x: content.x + ui::px(10.0, scale),
            y,
            width: ui::px(38.0, scale),
            font_size: tokens.caption,
            color: theme.sidebar_text_dim,
            bold: false,
        });
        labels.push(Label {
            text: line.clone(),
            x: content.x + ui::px(54.0, scale),
            y,
            width: (content.width - ui::px(70.0, scale)).max(40.0),
            font_size: tokens.small,
            color: json_line_color(line, theme),
            bold: false,
        });
        y += lh;
    }

    if info.pretty_lines.len() > vis {
        let track = Rect::new(
            content.right() - ui::px(7.0, scale),
            content.y + ui::px(4.0, scale),
            ui::px(5.0, scale),
            (content.height - ui::px(8.0, scale)).max(1.0),
        );
        ui::scrollbar(
            quads,
            track,
            scroll_row,
            info.pretty_lines.len(),
            vis,
            theme,
            scale,
        );
    }

    JsonBarLayout {
        btn_format,
        btn_minify,
    }
}

// =========================================================================
// 5 & 6. Large File Viewer & Hex Viewer Frame Builders
// =========================================================================

pub fn build_large_file_frame(
    viewer: &mut LargeFileViewer,
    rect: Rect,
    metrics: CellMetrics,
    theme: &Theme,
) -> Frame {
    let cols = (rect.width / metrics.width).floor().max(1.0) as usize;
    let rows = (rect.height / metrics.height).floor().max(1.0) as usize;
    let start_row = viewer.scroll_row;
    let scroll_col = viewer.scroll_col;
    let total_digits = (viewer.line_count().max(1).ilog10() as usize + 1).max(5);
    let visible = viewer.read_visible_lines(start_row, rows).to_vec();

    let mut frame_rows = Vec::with_capacity(rows);
    for idx in 0..rows {
        let mut row = Row::default();
        if let Some(line) = visible.get(idx) {
            let prefix = format!("{:>width$} │ ", start_row + idx + 1, width = total_digits);
            let prefix_len = prefix.len();
            let text_slice: String = line
                .chars()
                .skip(scroll_col)
                .take(cols.saturating_sub(total_digits + 3))
                .collect();
            let full = format!("{prefix}{text_slice}");
            row.runs
                .push(Run::plain(0..prefix_len, theme.sidebar_text_dim));
            if full.len() > prefix_len {
                row.runs
                    .push(Run::plain(prefix_len..full.len(), theme.foreground));
            }
            row.text = full;
        }
        frame_rows.push(row);
    }
    Frame {
        rows: frame_rows,
        cols,
        cursor: None,
        background: theme.background,
    }
}

pub fn build_hex_viewer_frame(
    viewer: &HexViewer,
    rect: Rect,
    metrics: CellMetrics,
    theme: &Theme,
) -> Frame {
    let cols = (rect.width / metrics.width).floor().max(1.0) as usize;
    let rows = (rect.height / metrics.height).floor().max(1.0) as usize;
    let lines = viewer.read_rows(viewer.scroll_row, rows);
    let mut frame_rows = Vec::with_capacity(rows);
    for idx in 0..rows {
        let mut row = Row::default();
        if let Some(line) = lines.get(idx) {
            let clipped: String = line.chars().take(cols).collect();
            let len = clipped.len();
            if len >= 10 {
                row.runs.push(Run::plain(0..8, theme.accent));
                let pipe = clipped.find('|').unwrap_or(len);
                if pipe > 8 {
                    row.runs.push(Run::plain(8..pipe, theme.foreground));
                }
                if pipe < len {
                    row.runs.push(Run::plain(pipe..len, theme.ansi[2]));
                }
            } else {
                row.runs.push(Run::plain(0..len, theme.foreground));
            }
            row.text = clipped;
        }
        frame_rows.push(row);
    }
    Frame {
        rows: frame_rows,
        cols,
        cursor: None,
        background: theme.background,
    }
}

// =========================================================================
// 7. Editor Overlays: Git Gutter, LSP Diagnostics, Overview Ruler, Conflict Banner
// =========================================================================

#[allow(clippy::too_many_arguments)]
pub fn push_git_gutter_quads(
    editor: &Editor,
    diff: &FileGutterDiff,
    gutter_rect: Rect,
    frame: &Frame,
    metrics: CellMetrics,
    theme: &Theme,
    scale: f32,
    quads: &mut Vec<Quad>,
) {
    if diff.marks.is_empty() {
        return;
    }
    let vis_rows = editor.visible_visual_rows(frame.rows.len(), frame.cols);
    let bar_w = ui::px(3.0, scale).max(2.0);
    let x = gutter_rect.right() + ui::px(4.0, scale);
    for (row_idx, vr) in vis_rows.iter().enumerate() {
        if vr.is_continuation {
            continue;
        }
        let Some(&mark) = diff.marks.get(&vr.logical_row) else {
            continue;
        };
        let y = gutter_rect.y + row_idx as f32 * metrics.height;
        match mark {
            GutterMark::Added => {
                quads.push(Quad::new(
                    x,
                    y,
                    bar_w,
                    metrics.height,
                    to_linear(theme.ansi[2], 0.9),
                ));
            }
            GutterMark::Modified => {
                quads.push(Quad::new(
                    x,
                    y,
                    bar_w,
                    metrics.height,
                    to_linear(theme.ansi[4], 0.9),
                ));
            }
            GutterMark::DeletedAbove => {
                quads.push(Quad::new(
                    x,
                    y,
                    ui::px(6.0, scale),
                    ui::px(2.5, scale).max(2.0),
                    to_linear(theme.ansi[1], 0.95),
                ));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn push_lsp_diagnostic_quads(
    editor: &Editor,
    diagnostics: &[LspDiagnostic],
    gutter_rect: Rect,
    body_rect: Rect,
    frame: &Frame,
    metrics: CellMetrics,
    theme: &Theme,
    scale: f32,
    quads: &mut Vec<Quad>,
) {
    if diagnostics.is_empty() {
        return;
    }
    let vis_rows = editor.visible_visual_rows(frame.rows.len(), frame.cols);
    let ul_h = ui::px(2.0, scale).max(1.5);
    let dot_sz = ui::px(5.0, scale).max(4.0);

    for diag in diagnostics {
        let color = match diag.severity {
            DiagnosticSeverity::Error => theme.ansi[1],
            DiagnosticSeverity::Warning => theme.ansi[3],
            DiagnosticSeverity::Info | DiagnosticSeverity::Hint => theme.ansi[4],
        };
        let start_vcol = editor.line_col_to_visual(diag.row, diag.col_start);
        let end_vcol = editor
            .line_col_to_visual(diag.row, diag.col_end)
            .max(start_vcol + 1);
        for (row_idx, vr) in vis_rows.iter().enumerate() {
            if vr.logical_row != diag.row {
                continue;
            }
            if !vr.is_continuation {
                // Gutter severity dot
                quads.push(Quad::rounded(
                    (gutter_rect.x - ui::px(7.0, scale)).max(gutter_rect.x - dot_sz),
                    gutter_rect.y
                        + row_idx as f32 * metrics.height
                        + (metrics.height - dot_sz) * 0.5,
                    dot_sz,
                    dot_sz,
                    dot_sz * 0.5,
                    to_linear(color, 0.95),
                ));
            }
            let seg_start = if editor.word_wrap {
                vr.vcol_start
            } else {
                editor.scroll_col
            };
            let seg_end = if editor.word_wrap {
                vr.vcol_end
            } else {
                seg_start + frame.cols
            };
            if end_vcol <= seg_start || start_vcol >= seg_end {
                continue;
            }
            let vis_start = start_vcol.saturating_sub(seg_start);
            let vis_end = end_vcol
                .min(seg_end)
                .saturating_sub(seg_start)
                .min(frame.cols);
            if vis_end > vis_start {
                let dx = body_rect.x + vis_start as f32 * metrics.width;
                let dy = body_rect.y + row_idx as f32 * metrics.height + metrics.height - ul_h;
                let dw = (vis_end - vis_start) as f32 * metrics.width;
                quads.push(Quad::new(dx, dy, dw, ul_h, to_linear(color, 0.92)));
            }
        }
    }
}

/// Overview ruler marks rendered on the scrollbar track: Git hunks, search hits,
/// LSP diagnostics, and active cursor line.
#[allow(clippy::too_many_arguments)]
pub fn push_overview_ruler_marks(
    track: Rect,
    total_lines: usize,
    cursor_row: usize,
    matches: &[FileMatch],
    git_diff: Option<&FileGutterDiff>,
    diagnostics: &[LspDiagnostic],
    theme: &Theme,
    quads: &mut Vec<Quad>,
) {
    if total_lines == 0 || track.height < 8.0 {
        return;
    }
    let y_for = |row: usize| -> f32 {
        let frac = (row as f32 / total_lines as f32).clamp(0.0, 1.0);
        track.y + frac * (track.height - 2.0)
    };

    if let Some(diff) = git_diff {
        for (&row, &mark) in diff.marks.iter().take(400) {
            let color = match mark {
                GutterMark::Added => theme.ansi[2],
                GutterMark::Modified => theme.ansi[4],
                GutterMark::DeletedAbove => theme.ansi[1],
            };
            quads.push(Quad::new(
                track.x,
                y_for(row),
                track.width * 0.5,
                2.0,
                to_linear(color, 0.75),
            ));
        }
    }
    for m in matches.iter().take(300) {
        quads.push(Quad::new(
            track.x + track.width * 0.4,
            y_for(m.row),
            track.width * 0.6,
            2.0,
            to_linear(theme.ansi[3], 0.9),
        ));
    }
    for d in diagnostics.iter().take(200) {
        let color = match d.severity {
            DiagnosticSeverity::Error => theme.ansi[1],
            DiagnosticSeverity::Warning => theme.ansi[3],
            _ => theme.ansi[4],
        };
        quads.push(Quad::new(
            track.x,
            y_for(d.row),
            track.width,
            2.5,
            to_linear(color, 0.95),
        ));
    }
    // Cursor line indicator
    quads.push(Quad::new(
        track.x,
        y_for(cursor_row),
        track.width,
        2.0,
        to_linear(theme.accent, 0.95),
    ));
}

#[derive(Clone, Debug, Default)]
pub struct ConflictBannerLayout {
    pub bar: Rect,
    pub btn_reload: Rect,
    pub btn_keep: Rect,
}

#[allow(clippy::too_many_arguments)]
pub fn draw_conflict_banner(
    area: Rect,
    quads: &mut Vec<Quad>,
    labels: &mut Vec<Label>,
    theme: &Theme,
    tokens: Tokens,
    scale: f32,
    cursor: (f32, f32),
) -> ConflictBannerLayout {
    let h = ui::px(28.0, scale);
    let bar = Rect::new(area.x, area.y, area.width, h);
    quads.push(Quad::new(
        bar.x,
        bar.y,
        bar.width,
        bar.height,
        to_linear(ui::mix(theme.background, theme.ansi[3], 0.18), 1.0),
    ));
    quads.push(Quad::new(
        bar.x,
        bar.bottom() - 1.0,
        bar.width,
        1.0,
        to_linear(theme.ansi[3], 0.65),
    ));
    let btn_h = ui::px(20.0, scale);
    let btn_y = bar.y + ((h - btn_h) * 0.5).max(0.0);
    let keep_w = ui::px(76.0, scale);
    let rel_w = ui::px(64.0, scale);
    let btn_keep = Rect::new(
        bar.right() - ui::px(10.0, scale) - keep_w,
        btn_y,
        keep_w,
        btn_h,
    );
    let btn_reload = Rect::new(btn_keep.x - ui::px(6.0, scale) - rel_w, btn_y, rel_w, btn_h);
    let (cx, cy) = cursor;

    ui::button(
        quads,
        labels,
        ButtonSpec {
            rect: btn_reload,
            label: "Reload",
            kind: ButtonKind::Primary,
            enabled: true,
            hovered: btn_reload.contains(cx, cy),
            focused: false,
        },
        theme,
        tokens,
    );
    ui::button(
        quads,
        labels,
        ButtonSpec {
            rect: btn_keep,
            label: "Keep Mine",
            kind: ButtonKind::Secondary,
            enabled: true,
            hovered: btn_keep.contains(cx, cy),
            focused: false,
        },
        theme,
        tokens,
    );
    labels.push(Label {
        text: "File changed on disk while buffer has unsaved edits.".to_owned(),
        x: bar.x + ui::px(12.0, scale),
        y: bar.y + ((h - tokens.caption) * 0.5).max(0.0),
        width: (btn_reload.x - bar.x - ui::px(18.0, scale)).max(1.0),
        font_size: tokens.caption,
        color: theme.ansi[3],
        bold: true,
    });
    ConflictBannerLayout {
        bar,
        btn_reload,
        btn_keep,
    }
}

// =========================================================================
// 8. LSP Floating Hover Popover & Completion Popup
// =========================================================================

#[allow(clippy::too_many_arguments)]
pub fn draw_hover_popover(
    text: &str,
    anchor: (f32, f32),
    bounds: Rect,
    overlay_quads: &mut Vec<Quad>,
    labels: &mut Vec<Label>,
    theme: &Theme,
    tokens: Tokens,
    scale: f32,
) -> Rect {
    let lines: Vec<&str> = text.lines().take(8).collect();
    let max_chars = lines
        .iter()
        .map(|l| l.chars().count())
        .max()
        .unwrap_or(16)
        .clamp(16, 72);
    let w = (max_chars as f32 * tokens.small * 0.62 + ui::px(22.0, scale))
        .min((bounds.width - ui::px(20.0, scale)).max(160.0));
    let lh = tokens.small * 1.38;
    let h = (lines.len().max(1) as f32 * lh + ui::px(14.0, scale)).min(ui::px(200.0, scale));
    let x = anchor.0.clamp(
        bounds.x + 6.0,
        (bounds.right() - w - 6.0).max(bounds.x + 6.0),
    );
    let y = if anchor.1 - h - 6.0 >= bounds.y {
        anchor.1 - h - 6.0
    } else {
        (anchor.1 + ui::px(22.0, scale)).min(bounds.bottom() - h - 6.0)
    };
    let card = Rect::new(x, y, w, h);
    overlay_quads.push(Quad::rounded(
        card.x - 1.0,
        card.y - 1.0,
        card.width + 2.0,
        card.height + 2.0,
        ui::px(7.0, scale),
        to_linear(theme.accent, 0.55),
    ));
    overlay_quads.push(Quad::rounded(
        card.x,
        card.y,
        card.width,
        card.height,
        ui::px(6.0, scale),
        to_linear(theme.sidebar_background, 0.98),
    ));
    let mut ly = card.y + ui::px(7.0, scale);
    for (idx, line) in lines.iter().enumerate() {
        labels.push(Label {
            text: (*line).chars().take(86).collect(),
            x: card.x + ui::px(10.0, scale),
            y: ly,
            width: (card.width - ui::px(20.0, scale)).max(20.0),
            font_size: tokens.small,
            color: if idx == 0 {
                theme.accent
            } else {
                theme.foreground
            },
            bold: idx == 0,
        });
        ly += lh;
    }
    card
}

#[allow(clippy::too_many_arguments)]
pub fn draw_completion_popup(
    items: &[LspCompletionItem],
    selected: usize,
    anchor: (f32, f32),
    bounds: Rect,
    overlay_quads: &mut Vec<Quad>,
    labels: &mut Vec<Label>,
    theme: &Theme,
    tokens: Tokens,
    scale: f32,
) -> (Rect, Vec<Rect>) {
    let visible = items.len().min(8);
    let row_h = ui::px(24.0, scale);
    let w = ui::px(320.0, scale).min((bounds.width - ui::px(20.0, scale)).max(180.0));
    let h = visible as f32 * row_h + ui::px(10.0, scale);
    let x = anchor.0.clamp(
        bounds.x + 6.0,
        (bounds.right() - w - 6.0).max(bounds.x + 6.0),
    );
    let y = if anchor.1 + h + 6.0 <= bounds.bottom() {
        anchor.1 + 4.0
    } else {
        (anchor.1 - h - ui::px(18.0, scale)).max(bounds.y + 6.0)
    };
    let card = Rect::new(x, y, w, h);
    overlay_quads.push(Quad::rounded(
        card.x - 1.0,
        card.y - 1.0,
        card.width + 2.0,
        card.height + 2.0,
        ui::px(7.0, scale),
        to_linear(theme.border, 1.0),
    ));
    overlay_quads.push(Quad::rounded(
        card.x,
        card.y,
        card.width,
        card.height,
        ui::px(6.0, scale),
        to_linear(theme.sidebar_background, 0.98),
    ));

    let scroll = selected.saturating_sub(visible.saturating_sub(1));
    let mut row_rects = Vec::with_capacity(visible);
    let mut ry = card.y + ui::px(5.0, scale);
    for (idx, item) in items.iter().enumerate().skip(scroll).take(visible) {
        let rr = Rect::new(
            card.x + ui::px(5.0, scale),
            ry,
            (card.width - ui::px(10.0, scale)).max(1.0),
            row_h,
        );
        if idx == selected {
            overlay_quads.push(Quad::rounded(
                rr.x,
                rr.y,
                rr.width,
                rr.height,
                ui::px(4.0, scale),
                to_linear(theme.sidebar_active, 1.0),
            ));
        }
        labels.push(Label {
            text: item.kind_badge.to_owned(),
            x: rr.x + ui::px(6.0, scale),
            y: rr.y + ((row_h - tokens.caption) * 0.5).max(0.0),
            width: ui::px(38.0, scale),
            font_size: tokens.caption,
            color: theme.accent,
            bold: true,
        });
        labels.push(Label {
            text: item.label.clone(),
            x: rr.x + ui::px(46.0, scale),
            y: rr.y + ((row_h - tokens.small) * 0.5).max(0.0),
            width: (rr.width - ui::px(54.0, scale)).max(20.0),
            font_size: tokens.small,
            color: if idx == selected {
                theme.foreground
            } else {
                theme.sidebar_text
            },
            bold: idx == selected,
        });
        row_rects.push(rr);
        ry += row_h;
    }
    (card, row_rects)
}

// =========================================================================
// 9. Outline (`Cmd/Ctrl+Shift+O`) & LSP Rename (`F2`) Modals
// =========================================================================

#[allow(clippy::too_many_arguments)]
pub fn draw_outline_modal(
    query: &str,
    symbols: &[DocumentSymbol],
    filtered_indices: &[usize],
    selected: usize,
    window_rect: Rect,
    card: Rect,
    overlay_rows: &[Rect],
    quads: &mut Vec<Quad>,
    labels: &mut Vec<Label>,
    theme: &Theme,
    tokens: Tokens,
    scale: f32,
    cursor: (f32, f32),
) {
    draw_modal_backdrop_and_shell(quads, window_rect, card, theme, scale);
    let pad = ui::px(14.0, scale);
    let in_rect = Rect::new(
        card.x + pad,
        card.y + ui::px(12.0, scale),
        (card.width - pad * 2.0).max(1.0),
        ui::px(30.0, scale),
    );
    quads.push(Quad::rounded(
        in_rect.x,
        in_rect.y,
        in_rect.width,
        in_rect.height,
        ui::px(6.0, scale),
        to_linear(theme.background, 1.0),
    ));
    quads.push(Quad::new(
        in_rect.x,
        in_rect.bottom() - ui::px(1.5, scale),
        in_rect.width,
        ui::px(1.5, scale),
        to_linear(theme.accent, 1.0),
    ));
    let prompt = if query.is_empty() {
        "Go to Symbol in File… (type to filter) |".to_owned()
    } else {
        format!("@{query}|")
    };
    labels.push(Label {
        text: prompt,
        x: in_rect.x + ui::px(10.0, scale),
        y: in_rect.y + ((in_rect.height - tokens.body) * 0.5).max(0.0),
        width: (in_rect.width - ui::px(20.0, scale)).max(1.0),
        font_size: tokens.body,
        color: if query.is_empty() {
            theme.sidebar_text_dim
        } else {
            theme.foreground
        },
        bold: false,
    });

    if filtered_indices.is_empty() {
        labels.push(Label {
            text: "No matching symbols in current file.".to_owned(),
            x: card.x + pad,
            y: card.y + ui::px(60.0, scale),
            width: (card.width - pad * 2.0).max(1.0),
            font_size: tokens.small,
            color: theme.sidebar_text_dim,
            bold: false,
        });
        return;
    }

    let (cx, cy) = cursor;
    let scroll = selected.saturating_sub(overlay_rows.len().saturating_sub(1));
    for (slot_idx, &rr) in overlay_rows.iter().enumerate() {
        let Some(&sym_idx) = filtered_indices.get(scroll + slot_idx) else {
            break;
        };
        let Some(sym) = symbols.get(sym_idx) else {
            continue;
        };
        let is_sel = scroll + slot_idx == selected;
        if is_sel || rr.contains(cx, cy) {
            quads.push(Quad::rounded(
                rr.x,
                rr.y,
                rr.width,
                rr.height,
                ui::px(5.0, scale),
                to_linear(
                    if is_sel {
                        theme.sidebar_active
                    } else {
                        theme.sidebar_hover
                    },
                    1.0,
                ),
            ));
        }
        labels.push(Label {
            text: sym.kind.badge().to_owned(),
            x: rr.x + ui::px(8.0, scale),
            y: rr.y + ((rr.height - tokens.caption) * 0.5).max(0.0),
            width: ui::px(48.0, scale),
            font_size: tokens.caption,
            color: theme.accent,
            bold: true,
        });
        let title = match &sym.container {
            Some(c) => format!("{c}::{}", sym.name),
            None => sym.name.clone(),
        };
        let line_badge = format!("Ln {}", sym.row + 1);
        labels.push(Label {
            text: title,
            x: rr.x + ui::px(60.0, scale),
            y: rr.y + ((rr.height - tokens.small) * 0.5).max(0.0),
            width: (rr.width - ui::px(120.0, scale)).max(20.0),
            font_size: tokens.small,
            color: theme.foreground,
            bold: is_sel,
        });
        labels.push(Label {
            text: line_badge,
            x: rr.right() - ui::px(54.0, scale),
            y: rr.y + ((rr.height - tokens.caption) * 0.5).max(0.0),
            width: ui::px(48.0, scale),
            font_size: tokens.caption,
            color: theme.sidebar_text_dim,
            bold: false,
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub fn draw_rename_symbol_modal(
    old_name: &str,
    input: &str,
    window_rect: Rect,
    card: Rect,
    btn_ok: Rect,
    btn_cancel: Rect,
    quads: &mut Vec<Quad>,
    labels: &mut Vec<Label>,
    theme: &Theme,
    tokens: Tokens,
    scale: f32,
    cursor: (f32, f32),
) {
    draw_modal_backdrop_and_shell(quads, window_rect, card, theme, scale);
    let pad = ui::px(16.0, scale);
    labels.push(Label {
        text: format!("Rename Symbol ({old_name})"),
        x: card.x + pad,
        y: card.y + ui::px(14.0, scale),
        width: (card.width - pad * 2.0).max(1.0),
        font_size: tokens.body,
        color: theme.foreground,
        bold: true,
    });
    let in_rect = Rect::new(
        card.x + pad,
        card.y + ui::px(48.0, scale),
        (card.width - pad * 2.0).max(1.0),
        ui::px(32.0, scale),
    );
    quads.push(Quad::rounded(
        in_rect.x,
        in_rect.y,
        in_rect.width,
        in_rect.height,
        ui::px(5.0, scale),
        to_linear(theme.background, 1.0),
    ));
    quads.push(Quad::new(
        in_rect.x,
        in_rect.bottom() - ui::px(1.5, scale),
        in_rect.width,
        ui::px(1.5, scale),
        to_linear(theme.accent, 1.0),
    ));
    labels.push(Label {
        text: format!("{input}|"),
        x: in_rect.x + ui::px(10.0, scale),
        y: in_rect.y + ((in_rect.height - tokens.body) * 0.5).max(0.0),
        width: (in_rect.width - ui::px(20.0, scale)).max(1.0),
        font_size: tokens.body,
        color: theme.foreground,
        bold: false,
    });
    let (cx, cy) = cursor;
    ui::button(
        quads,
        labels,
        ButtonSpec {
            rect: btn_ok,
            label: "Rename",
            kind: ButtonKind::Primary,
            enabled: !input.trim().is_empty(),
            hovered: btn_ok.contains(cx, cy),
            focused: false,
        },
        theme,
        tokens,
    );
    ui::button(
        quads,
        labels,
        ButtonSpec {
            rect: btn_cancel,
            label: "Cancel",
            kind: ButtonKind::Secondary,
            enabled: true,
            hovered: btn_cancel.contains(cx, cy),
            focused: false,
        },
        theme,
        tokens,
    );
}

fn draw_modal_backdrop_and_shell(
    quads: &mut Vec<Quad>,
    window_rect: Rect,
    card: Rect,
    theme: &Theme,
    scale: f32,
) {
    quads.push(Quad::new(
        window_rect.x,
        window_rect.y,
        window_rect.width,
        window_rect.height,
        [0.0, 0.0, 0.0, 0.52],
    ));
    let r = ui::px(10.0, scale);
    quads.push(Quad::rounded(
        card.x - 1.0,
        card.y - 1.0,
        card.width + 2.0,
        card.height + 2.0,
        r + 1.0,
        to_linear(theme.border, 1.0),
    ));
    quads.push(Quad::rounded(
        card.x,
        card.y,
        card.width,
        card.height,
        r,
        to_linear(theme.sidebar_background, 1.0),
    ));
}
