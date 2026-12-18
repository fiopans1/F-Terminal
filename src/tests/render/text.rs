use super::*;
use crate::render::scene::{PaneLayer, Scene};
use crate::term::color::Theme;
use crate::term::frame::{Frame, Row, Run};

fn has_emoji_font(font_system: &FontSystem) -> bool {
    font_system.db().faces().any(|face| {
        face.post_script_name.to_ascii_lowercase().contains("emoji")
            || face
                .families
                .iter()
                .any(|(name, _)| name.to_ascii_lowercase().contains("emoji"))
    })
}

#[test]
fn non_ascii_text_uses_advanced_shaping() {
    assert_eq!(shaping_for("plain ascii"), Shaping::Basic);
    assert_eq!(shaping_for("prompt$ 🤖"), Shaping::Advanced);
}

#[test]
fn advanced_shaping_finds_an_emoji_fallback() {
    let mut font_system = FontSystem::new();
    if !has_emoji_font(&font_system) {
        return;
    }

    let family = choose_terminal_family(&mut font_system, None);
    let cell = measure_cell(&mut font_system, &family, 14.0, 18.2);
    let mut buffer = Buffer::new(&mut font_system, Metrics::new(14.0, 18.2));
    buffer.set_wrap(Wrap::None);
    buffer.set_size(Some(400.0), Some(18.2));

    let text = "a🤖b";
    let attrs = Attrs::new().family(Family::Name(&family));
    buffer.set_text(text, &attrs, shaping_for(text), None);
    buffer.shape_until_scroll(&mut font_system, false);

    let emoji_start = 'a'.len_utf8();
    let run = buffer.layout_runs().next().expect("shaped run");
    let glyph = run
        .glyphs
        .iter()
        .find(|glyph| glyph.start <= emoji_start && glyph.end > emoji_start)
        .expect("emoji glyph");
    let face = font_system.db().face(glyph.font_id).expect("font face");
    let from_emoji_font = face.post_script_name.to_ascii_lowercase().contains("emoji")
        || face
            .families
            .iter()
            .any(|(name, _)| name.to_ascii_lowercase().contains("emoji"));

    assert!(
        from_emoji_font,
        "emoji was shaped with {}",
        face.post_script_name
    );
    assert!(
        glyph.w >= cell.width * 1.5,
        "emoji advance {} is too narrow for a two-cell glyph (cell {})",
        glyph.w,
        cell.width
    );
}

fn test_device() -> (wgpu::Device, wgpu::Queue) {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::LowPower,
        force_fallback_adapter: false,
        compatible_surface: None,
        apply_limit_buckets: false,
    }))
    .expect("no GPU adapter available for the offscreen text test");
    pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
        .expect("failed to create the test device")
}

fn test_frame(text: &str, theme: &Theme) -> Frame {
    Frame {
        rows: vec![Row {
            text: text.into(),
            runs: vec![Run::plain(0..text.len(), theme.foreground)],
            backgrounds: vec![],
            decorations: Vec::new(),
            cells: Vec::new(),
        }],
        cols: 10,
        cursor: None,
        background: theme.background,
    }
}

#[derive(Clone, Copy)]
struct Target {
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
}

fn render_pipeline(
    pipeline: &mut TextPipeline,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    scene: &Scene<'_>,
    theme: &Theme,
    target: Target,
) -> wgpu::Texture {
    let Target {
        width,
        height,
        format,
    } = target;
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("offscreen frame"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

    pipeline.update_viewport(queue, width, height);
    pipeline.prepare(device, queue, scene, theme);

    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("offscreen text pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pipeline.render(&mut pass);
    }
    queue.submit(Some(encoder.finish()));
    texture
}

fn read_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    width: u32,
    height: u32,
) -> Vec<u8> {
    let bytes_per_row = width * 4;
    let alignment = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let padded_bytes_per_row = bytes_per_row.div_ceil(alignment) * alignment;
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("offscreen readback"),
        size: (padded_bytes_per_row * height) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded_bytes_per_row),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    queue.submit(Some(encoder.finish()));

    let slice = readback.slice(..);
    let (sender, receiver) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |result| {
        let _ = sender.send(result);
    });
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("device poll failed");
    receiver
        .recv()
        .expect("map callback dropped")
        .expect("buffer map failed");

    let mapped = slice.get_mapped_range().expect("mapped range");
    let mut packed = Vec::with_capacity((bytes_per_row * height) as usize);
    for row in 0..height as usize {
        let start = row * padded_bytes_per_row as usize;
        packed.extend_from_slice(&mapped[start..start + bytes_per_row as usize]);
    }
    drop(mapped);
    drop(readback);
    packed
}

fn has_ink(pixels: &[u8]) -> bool {
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .any(|pixel| pixel[0] > 10 || pixel[1] > 10 || pixel[2] > 10)
}

fn has_color(pixels: &[u8]) -> bool {
    pixels.as_chunks::<4>().0.iter().any(|pixel| {
        let max = pixel[0].max(pixel[1]).max(pixel[2]);
        let min = pixel[0].min(pixel[1]).min(pixel[2]);
        max > 30 && max - min > 25
    })
}

/// Offscreen render of a pane and a UI label. Verifies that glyphon
/// actually rasterizes glyphs with the same format the window uses.
#[test]
fn renders_glyphs_offscreen() {
    let (device, queue) = test_device();

    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let width = 460u32;
    let height = 120u32;
    let theme = Theme::tokyo_night();
    let mut pipeline = TextPipeline::new_isolated(&device, &queue, format, 1.0, &Config::default());

    let left = test_frame("hello", &theme);
    let right = test_frame("world", &theme);
    let scene = Scene {
        panes: vec![
            PaneLayer {
                id: 1,
                content: Rect::new(4.0, 4.0, 220.0, 50.0),
                frame: &left,
                dirty: true,
                dirty_rows: None,
                scroll_shift: 0,
                ghost: None,
                text_occlusion: None,
                dimmed: false,
            },
            PaneLayer {
                id: 2,
                content: Rect::new(234.0, 4.0, 220.0, 50.0),
                frame: &right,
                dirty: true,
                dirty_rows: None,
                scroll_shift: 0,
                ghost: None,
                text_occlusion: None,
                dimmed: false,
            },
        ],
        labels: vec![Label {
            text: "Terminals".into(),
            x: 4.0,
            y: 76.0,
            width: 200.0,
            font_size: 14.0,
            color: theme.sidebar_text,
            bold: true,
        }],
        quads: vec![],
        images: vec![],
        overlay_quads: vec![],
    };

    let texture = render_pipeline(
        &mut pipeline,
        &device,
        &queue,
        &scene,
        &theme,
        Target {
            width,
            height,
            format,
        },
    );
    let data = read_texture(&device, &queue, &texture, width, height);

    let mut left_pixels = 0usize;
    let mut right_pixels = 0usize;
    let mut label_pixels = 0usize;
    for row in 0..height as usize {
        for column in 0..width as usize {
            let offset = (row * width as usize + column) * 4;
            if data[offset] > 10 || data[offset + 1] > 10 || data[offset + 2] > 10 {
                if row > 70 {
                    label_pixels += 1;
                } else if column < 230 {
                    left_pixels += 1;
                } else {
                    right_pixels += 1;
                }
            }
        }
    }

    assert!(
        left_pixels > 10,
        "expected rasterized glyphs in the left pane, found {left_pixels}"
    );
    assert!(
        right_pixels > 10,
        "expected rasterized glyphs in the right pane, found {right_pixels}"
    );
    assert!(
        label_pixels > 10,
        "expected rasterized UI label glyphs, found {label_pixels}"
    );
}

#[test]
fn reshapes_clean_rows_after_skipping_a_frame() {
    let (device, queue) = test_device();
    let config = Config::default();
    let theme = Theme::tokyo_night();
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let mut pipeline = TextPipeline::new_isolated(&device, &queue, format, 1.0, &config);
    pipeline.update_viewport(&queue, 120, 40);
    let old = test_frame("A", &theme);
    let new = test_frame("Z", &theme);
    let scene = |frame, dirty| Scene {
        panes: vec![PaneLayer {
            id: 1,
            content: Rect::new(0.0, 0.0, 120.0, 40.0),
            frame,
            dirty,
            dirty_rows: None,
            scroll_shift: 0,
            ghost: None,
            text_occlusion: None,
            dimmed: false,
        }],
        labels: vec![],
        quads: vec![],
        images: vec![],
        overlay_quads: vec![],
    };
    let first_glyph = |pipeline: &TextPipeline| {
        pipeline.pane_buffers[&1].rows[0]
            .primary
            .layout_runs()
            .next()
            .unwrap()
            .glyphs[0]
            .glyph_id
    };

    pipeline.prepare(&device, &queue, &scene(&old, true), &theme);
    let old_glyph = first_glyph(&pipeline);
    pipeline.invalidate_panes();
    pipeline.prepare(&device, &queue, &scene(&new, false), &theme);

    assert_ne!(first_glyph(&pipeline), old_glyph);
}

#[test]
fn renders_color_emoji_with_fallback() {
    let (device, queue) = test_device();
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let theme = Theme::tokyo_night();
    let config = Config::default();
    let mut pipeline = TextPipeline::new_isolated(&device, &queue, format, 1.0, &config);

    {
        let shared = pipeline.shared.borrow();
        if !has_emoji_font(&shared.font_system) {
            return;
        }
    }

    let frame = test_frame("🤖", &theme);
    let scene = Scene {
        panes: vec![PaneLayer {
            id: 1,
            content: Rect::new(4.0, 4.0, 120.0, 40.0),
            frame: &frame,
            dirty: true,
            dirty_rows: None,
            scroll_shift: 0,
            ghost: None,
            text_occlusion: None,
            dimmed: false,
        }],
        labels: vec![],
        quads: vec![],
        images: vec![],
        overlay_quads: vec![],
    };
    let width = 140;
    let height = 60;
    let texture = render_pipeline(
        &mut pipeline,
        &device,
        &queue,
        &scene,
        &theme,
        Target {
            width,
            height,
            format,
        },
    );
    let data = read_texture(&device, &queue, &texture, width, height);

    assert!(has_ink(&data), "expected rasterized emoji ink");
    assert!(
        has_color(&data),
        "expected the emoji fallback glyph to keep its color"
    );
}

#[test]
fn shared_text_atlas_survives_alternating_window_renders() {
    let (device, queue) = test_device();
    let config = Config::default();
    let shared = Rc::new(RefCell::new(SharedText::new(&device, &config)));

    let first_format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let second_format = wgpu::TextureFormat::Bgra8UnormSrgb;
    let mut first = TextPipeline::new(&device, &queue, first_format, 1.0, &config, shared.clone());
    let mut second = TextPipeline::new(&device, &queue, second_format, 1.5, &config, shared);

    let theme = Theme::tokyo_night();
    let first_frame = test_frame("alpha", &theme);
    let second_frame = test_frame("beta", &theme);
    let first_scene = Scene {
        panes: vec![PaneLayer {
            id: 1,
            content: Rect::new(4.0, 4.0, 180.0, 60.0),
            frame: &first_frame,
            dirty: true,
            dirty_rows: None,
            scroll_shift: 0,
            ghost: None,
            text_occlusion: None,
            dimmed: false,
        }],
        labels: vec![],
        quads: vec![],
        images: vec![],
        overlay_quads: vec![],
    };
    let second_scene = Scene {
        panes: vec![PaneLayer {
            id: 2,
            content: Rect::new(4.0, 4.0, 180.0, 60.0),
            frame: &second_frame,
            dirty: true,
            dirty_rows: None,
            scroll_shift: 0,
            ghost: None,
            text_occlusion: None,
            dimmed: false,
        }],
        labels: vec![],
        quads: vec![],
        images: vec![],
        overlay_quads: vec![],
    };

    let first_texture = render_pipeline(
        &mut first,
        &device,
        &queue,
        &first_scene,
        &theme,
        Target {
            width: 220,
            height: 90,
            format: first_format,
        },
    );
    let second_texture = render_pipeline(
        &mut second,
        &device,
        &queue,
        &second_scene,
        &theme,
        Target {
            width: 260,
            height: 120,
            format: second_format,
        },
    );
    // Render the first window again after the second one used the same
    // shared atlas and vertex buffers.
    let first_again = render_pipeline(
        &mut first,
        &device,
        &queue,
        &first_scene,
        &theme,
        Target {
            width: 220,
            height: 90,
            format: first_format,
        },
    );

    assert!(has_ink(&read_texture(
        &device,
        &queue,
        &first_texture,
        220,
        90
    )));
    assert!(has_ink(&read_texture(
        &device,
        &queue,
        &second_texture,
        260,
        120
    )));
    assert!(has_ink(&read_texture(
        &device,
        &queue,
        &first_again,
        220,
        90
    )));
}

#[test]
fn release_idle_caches_drops_buffers_and_rebuilds_cleanly() {
    let (device, queue) = test_device();
    let config = Config::default();
    let theme = Theme::foundry();
    let format = wgpu::TextureFormat::Bgra8UnormSrgb;
    let mut pipeline = TextPipeline::new_isolated(&device, &queue, format, 1.0, &config);

    let frame = test_frame("memory test", &theme);
    let scene = Scene {
        panes: vec![PaneLayer {
            id: 1,
            content: Rect::new(4.0, 4.0, 180.0, 60.0),
            frame: &frame,
            dirty: true,
            dirty_rows: None,
            scroll_shift: 0,
            ghost: None,
            text_occlusion: None,
            dimmed: false,
        }],
        labels: vec![Label {
            text: "Idle label".into(),
            x: 8.0,
            y: 32.0,
            width: 180.0,
            font_size: 13.0,
            color: theme.foreground,
            bold: false,
        }],
        quads: Vec::new(),
        images: Vec::new(),
        overlay_quads: Vec::new(),
    };
    let target = Target {
        width: 200,
        height: 60,
        format,
    };

    let before = render_pipeline(&mut pipeline, &device, &queue, &scene, &theme, target);
    assert!(has_ink(&read_texture(&device, &queue, &before, 200, 60)));
    assert!(!pipeline.pane_buffers.is_empty());
    assert!(!pipeline.label_buffers.is_empty());

    pipeline.release_idle_caches();
    assert!(pipeline.pane_buffers.is_empty());
    assert!(pipeline.label_buffers.is_empty());
    assert!(pipeline.label_cache.is_empty());
    assert!(pipeline.measure_cache.is_empty());

    let after = render_pipeline(&mut pipeline, &device, &queue, &scene, &theme, target);
    assert!(has_ink(&read_texture(&device, &queue, &after, 200, 60)));
}

#[test]
fn plain_ascii_row_keeps_single_buffer_fast_path() {
    let (device, queue) = test_device();
    let config = Config::default();
    let theme = Theme::foundry();
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let mut pipeline = TextPipeline::new_isolated(&device, &queue, format, 1.0, &config);
    let metrics = pipeline.cell_metrics();

    let size = crate::term::GridSize { cols: 40, lines: 2 };
    let mut term = alacritty_terminal::term::Term::new(
        alacritty_terminal::term::Config::default(),
        &size,
        alacritty_terminal::event::VoidListener,
    );
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
    parser.advance(&mut term, b"user@host:~$ git status");
    let frame = crate::term::frame::build(&term, &theme);

    let width = (size.cols as f32 * metrics.width).ceil();
    let height = (size.lines as f32 * metrics.height).ceil();
    let scene = Scene {
        panes: vec![PaneLayer {
            id: 1,
            content: Rect::new(0.0, 0.0, width, height),
            frame: &frame,
            dirty: true,
            dirty_rows: None,
            scroll_shift: 0,
            ghost: None,
            text_occlusion: None,
            dimmed: false,
        }],
        labels: Vec::new(),
        quads: Vec::new(),
        images: Vec::new(),
        overlay_quads: Vec::new(),
    };
    pipeline.update_viewport(&queue, width as u32, height as u32);
    pipeline.prepare(&device, &queue, &scene, &theme);

    assert_eq!(pipeline.pane_buffers[&1].rows[0].active_chunks, 0);
}

#[test]
fn custom_prompt_icons_keep_typed_text_and_right_prompt_locked_to_grid() {
    let (device, queue) = test_device();
    let config = Config::default();
    let theme = Theme::foundry();
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let mut pipeline = TextPipeline::new_isolated(&device, &queue, format, 1.0, &config);
    let metrics = pipeline.cell_metrics();

    let size = crate::term::GridSize { cols: 80, lines: 2 };
    let mut term = alacritty_terminal::term::Term::new(
        alacritty_terminal::term::Config::default(),
        &size,
        alacritty_terminal::event::VoidListener,
    );
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
    // Simulate an Oh My Posh / Powerline prompt with Nerd Font icons, a typed
    // command, and a right-aligned clock ending at the last column.
    let prompt = concat!(
        "\x1b[30;47m \u{f17a} User@HOST \x1b[0m",
        "\x1b[37;46m\u{e0b0} \u{f015} ~ \x1b[0m",
        "\x1b[36m\u{e0b0}\x1b[0m ",
        "\x1b[93masdfghjkl\x1b[0m",
        "\x1b[s\x1b[1;73H\x1b[34m13:21:34\x1b[0m\x1b[u"
    );
    parser.advance(&mut term, prompt.as_bytes());
    let frame = crate::term::frame::build(&term, &theme);
    let cursor = frame.cursor.expect("cursor visible");

    let pane_w = (size.cols as f32 * metrics.width).ceil();
    let pane_h = (size.lines as f32 * metrics.height).ceil();
    let scene = Scene {
        panes: vec![PaneLayer {
            id: 1,
            content: Rect::new(0.0, 0.0, pane_w, pane_h),
            frame: &frame,
            dirty: true,
            dirty_rows: None,
            scroll_shift: 0,
            ghost: None,
            text_occlusion: None,
            dimmed: false,
        }],
        labels: Vec::new(),
        quads: Vec::new(),
        images: Vec::new(),
        overlay_quads: Vec::new(),
    };
    let texture = render_pipeline(
        &mut pipeline,
        &device,
        &queue,
        &scene,
        &theme,
        Target {
            width: pane_w as u32,
            height: pane_h as u32,
            format,
        },
    );

    let row_buf = &pipeline.pane_buffers[&1].rows[0];
    if row_buf.active_chunks > 0 {
        let chunks = &row_buf.chunks[..row_buf.active_chunks];
        let typed = chunks
            .iter()
            .find(|chunk| {
                chunk
                    .buffer
                    .lines
                    .first()
                    .is_some_and(|line| line.text().contains("asdfghjkl"))
            })
            .expect("typed command chunk");
        assert_eq!(
            typed.clip_end_col, cursor.col,
            "typed command must end right at the cursor column"
        );

        let clock = chunks
            .iter()
            .find(|chunk| {
                chunk
                    .buffer
                    .lines
                    .first()
                    .is_some_and(|line| line.text() == "13:21:34")
            })
            .expect("right-prompt clock chunk");
        assert_eq!(clock.col, 72);
        assert_eq!(clock.clip_end_col, 80);
    } else {
        let cells = row_cells_up_to(
            &frame.rows[0],
            frame.rows[0].text.trim_end_matches(' ').len(),
        );
        assert!(cell_buffer_is_aligned(
            &row_buf.primary,
            &cells,
            metrics.width
        ));
    }

    // Verify the right-most clock cell (col 79) actually has rasterized ink
    // inside the pane instead of being pushed off the right edge.
    let pixels = read_texture(&device, &queue, &texture, pane_w as u32, pane_h as u32);
    let last_col_start = (78.0 * metrics.width).floor() as usize;
    let last_col_end = (pane_w as usize).min((80.0 * metrics.width).ceil() as usize);
    let mut right_ink = 0usize;
    for y in 0..metrics.height.ceil() as usize {
        for x in last_col_start..last_col_end {
            let offset = (y * pane_w as usize + x) * 4;
            if offset + 3 < pixels.len()
                && (pixels[offset] > 10 || pixels[offset + 1] > 10 || pixels[offset + 2] > 10)
            {
                right_ink += 1;
            }
        }
    }
    assert!(
        right_ink > 0,
        "expected the right prompt last digits to render inside the pane"
    );
}

#[test]
fn wide_chars_and_emoji_keep_following_cells_at_exact_columns() {
    let (device, queue) = test_device();
    let config = Config::default();
    let theme = Theme::foundry();
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let mut pipeline = TextPipeline::new_isolated(&device, &queue, format, 1.0, &config);
    let metrics = pipeline.cell_metrics();

    let size = crate::term::GridSize { cols: 20, lines: 2 };
    let mut term = alacritty_terminal::term::Term::new(
        alacritty_terminal::term::Config::default(),
        &size,
        alacritty_terminal::event::VoidListener,
    );
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
    parser.advance(&mut term, "a🤖b界c".as_bytes());
    let frame = crate::term::frame::build(&term, &theme);
    assert_eq!(frame.cursor.unwrap().col, 7);

    let pane_w = (size.cols as f32 * metrics.width).ceil();
    let pane_h = (size.lines as f32 * metrics.height).ceil();
    let scene = Scene {
        panes: vec![PaneLayer {
            id: 1,
            content: Rect::new(0.0, 0.0, pane_w, pane_h),
            frame: &frame,
            dirty: true,
            dirty_rows: None,
            scroll_shift: 0,
            ghost: None,
            text_occlusion: None,
            dimmed: false,
        }],
        labels: Vec::new(),
        quads: Vec::new(),
        images: Vec::new(),
        overlay_quads: Vec::new(),
    };
    pipeline.update_viewport(&queue, pane_w as u32, pane_h as u32);
    pipeline.prepare(&device, &queue, &scene, &theme);

    let row_buf = &pipeline.pane_buffers[&1].rows[0];
    if row_buf.active_chunks > 0 {
        let chunks = &row_buf.chunks[..row_buf.active_chunks];
        let b_chunk = chunks
            .iter()
            .find(|chunk| {
                chunk
                    .buffer
                    .lines
                    .first()
                    .is_some_and(|line| line.text() == "b")
            })
            .expect("chunk for 'b'");
        let c_chunk = chunks
            .iter()
            .find(|chunk| {
                chunk
                    .buffer
                    .lines
                    .first()
                    .is_some_and(|line| line.text() == "c")
            })
            .expect("chunk for 'c'");
        assert_eq!(b_chunk.col, 3);
        assert_eq!(c_chunk.col, 6);
    } else {
        let cells = row_cells_up_to(
            &frame.rows[0],
            frame.rows[0].text.trim_end_matches(' ').len(),
        );
        assert!(cell_buffer_is_aligned(
            &row_buf.primary,
            &cells,
            metrics.width
        ));
    }
}
