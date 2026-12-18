use std::{
    num::NonZeroUsize,
    path::Path,
    sync::{Arc, atomic::AtomicBool},
    thread,
    time::{Duration, Instant},
};

use image::GenericImageView;
use ratatui::{
    Terminal,
    backend::TestBackend,
    layout::{Position, Rect, Size},
    style::Color,
    widgets::Clear,
};
use ratatui_image::FontSize;

use crate::{
    library::ReadingPosition,
    paper::PaperId,
    pdf::{PdfCache, PdfDocument},
};

use super::{
    GraphicsStatus, PageGraphics,
    layout::{DocumentLayout, Zoom},
    raster,
    worker::PageSource,
};

const FIXTURE: &[u8] = include_bytes!("../../tests/fixtures/continuous-pages.pdf");
const RETENTION_FIXTURE: &[u8] = include_bytes!("../../tests/fixtures/raster-retention.pdf");
const VIEWPORT: Rect = Rect::new(0, 0, 20, 6);
const RASTER_BOUNDS: (u32, u32) = (1600, 1600);
const WAIT_FOR_RASTER: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(5);
const PLACEHOLDER: char = '\u{10eeee}';

#[test]
fn mupdf_rasterizes_only_the_requested_physical_page() {
    let pdf = load_fixture();
    let ratios: Vec<_> = pdf
        .document
        .dimensions()
        .iter()
        .map(|page| page.height_over_width)
        .collect();
    assert_eq!(ratios, [4.0 / 3.0, 0.5, 1.25]);

    let portrait = raster::render(
        &source(&pdf.document, 1),
        &AtomicBool::new(false),
        RASTER_BOUNDS,
    )
    .unwrap();
    let landscape = raster::render(
        &source(&pdf.document, 2),
        &AtomicBool::new(false),
        RASTER_BOUNDS,
    )
    .unwrap();

    let edge = RASTER_BOUNDS.0;
    assert_eq!(portrait.dimensions(), (edge * 3 / 4, edge));
    assert_eq!(landscape.dimensions(), (edge, edge / 2));
    assert!(portrait.as_rgb8().is_some());
    assert!(landscape.as_rgb8().is_some());

    let red = portrait.get_pixel(portrait.width() / 2, portrait.height() / 2);
    let green = landscape.get_pixel(landscape.width() / 2, landscape.height() / 2);
    assert!(red[0] > red[1]);
    assert!(green[1] > green[0]);
    assert!(pdf.document.pages().iter().all(String::is_empty));
}

#[test]
fn raster_uses_the_rotated_crop_box_at_reader_and_thumbnail_scales() {
    // A 160 × 240 point crop inside a 240 × 320 page, rotated 90 degrees.
    let pdf = load_pdf(include_bytes!("../../tests/fixtures/rotated-crop.pdf"));
    let page = source(&pdf.document, 1);
    let cancelled = AtomicBool::new(false);

    let reader = raster::render(&page, &cancelled, RASTER_BOUNDS).unwrap();
    let thumbnail = super::thumbnail::first_page(pdf.document.path(), &cancelled).unwrap();

    assert_eq!(pdf.document.page_count(), 1);
    assert_eq!(pdf.document.dimensions()[0].height_over_width, 2.0 / 3.0);
    assert_eq!(reader.dimensions(), (1600, 1067));
    assert_eq!(thumbnail.dimensions(), (480, 320));
}

#[test]
fn failed_or_cancelled_render_cannot_return_another_pages_pixels() {
    let pdf = load_fixture();
    let missing = source(&pdf.document, 4);
    let error = raster::render(&missing, &AtomicBool::new(false), RASTER_BOUNDS).unwrap_err();
    assert!(error.to_string().contains("mutool draw"));

    let cancelled = raster::render(&missing, &AtomicBool::new(true), RASTER_BOUNDS).unwrap_err();
    assert_eq!(cancelled.kind(), std::io::ErrorKind::Interrupted);
}

#[test]
fn scroll_keeps_source_position_on_resize_and_reverses_across_the_seam() {
    let pdf = load_fixture();
    let cell = FontSize::new(10, 20);
    let mut layout = DocumentLayout::new(
        VIEWPORT.as_size(),
        cell,
        pdf.document.dimensions(),
        Default::default(),
        false,
    );
    let position = layout.scroll(ReadingPosition::default(), 11);
    let seam = layout.viewport(position);

    assert_eq!(seam.position.page, 1);
    assert_eq!(seam.slices.len(), 2);
    assert_eq!((seam.slices[0].skip, seam.slices[0].rows), (11, 3));
    assert_eq!((seam.slices[1].top, seam.slices[1].rows), (4, 2));
    assert!(seam.hit(VIEWPORT, Position::new(0, 3)).is_none());

    let mut graphics = PageGraphics::for_test();
    graphics.displayed_area = VIEWPORT;
    graphics.displayed = Some(seam);
    assert_eq!(graphics.visible_page_for(position), Some(1));

    let lower = layout.scroll(position, 2);
    assert_eq!(graphics.visible_page_for(lower), None);
    graphics.displayed = Some(layout.viewport(lower));
    assert_eq!(graphics.visible_page_for(lower), Some(2));

    let next = layout.scroll(position, 3);
    assert_eq!(next.page, 2);
    assert_eq!(next.pdf_scroll_row, 0);
    assert_eq!(layout.scroll(next, -3), position);

    let mut narrow = DocumentLayout::new(
        Size::new(10, 6),
        cell,
        pdf.document.dimensions(),
        Default::default(),
        false,
    );
    let resized = narrow.viewport(position);
    assert_eq!(resized.position.page, position.page);
    assert_eq!(resized.position.pdf_scroll_row, 5);

    // The short landscape page fits between two portrait pages. Reversing
    // across both seams must recover row 11 despite the rounding to row 5.
    let third = narrow.scroll(position, 5);
    assert_eq!((third.page, third.pdf_scroll_row), (3, 0));

    let back = narrow.scroll(third, -5);
    assert_eq!(narrow.viewport(back).position, resized.position);
    assert_eq!(layout.viewport(back).position, position);
}

#[test]
fn scrolling_against_the_last_page_limit_preserves_the_pre_resize_anchor() {
    let pdf = load_fixture();
    let cell = FontSize::new(10, 20);
    let pages = pdf.document.dimensions();
    let mut original = DocumentLayout::new(VIEWPORT.as_size(), cell, pages, Zoom::default(), false);
    let last = original.scroll(ReadingPosition::default(), i32::MAX);
    assert_eq!((last.page, last.pdf_scroll_row), (3, 7));

    for height in [10, 16] {
        let area = Size::new(VIEWPORT.width, height);
        let mut taller = DocumentLayout::new(area, cell, pages, Zoom::default(), false);
        let clamped = taller.viewport(last).position;
        assert_eq!(clamped.page, last.page);
        assert!(clamped.pdf_scroll_row < last.pdf_scroll_row);

        let blocked = taller.scroll(last, 1);
        assert_eq!(taller.viewport(blocked).position, clamped);
        assert_eq!(original.viewport(blocked).position, last);

        let reversed = taller.scroll(blocked, -1);
        if clamped.pdf_scroll_row == 0 {
            assert_eq!(reversed.page, 2);
        } else {
            assert_eq!(reversed.pdf_scroll_row, clamped.pdf_scroll_row - 1);
        }

        let returned = taller.scroll(reversed, 1);
        assert_eq!(original.viewport(returned).position, last);
    }
}

#[test]
fn page_gutters_only_separate_visible_physical_pages() {
    let cell = FontSize::new(10, 20);
    let area = Size::new(20, 10);
    let short_page = crate::pdf::PageDimensions {
        height_over_width: 0.25,
    };
    let mut layout = DocumentLayout::new(area, cell, &[short_page; 3], Zoom::default(), false);
    let first = ReadingPosition::default();

    let viewport = layout.viewport(first);
    let placements: Vec<_> = viewport
        .slices
        .iter()
        .map(|slice| (slice.key.page, slice.top, slice.rows))
        .collect();
    assert_eq!(placements, [(1, 0, 3), (2, 4, 3), (3, 8, 2)]);

    let last = layout.scroll(first, i32::MAX);
    let viewport = layout.viewport(last);
    assert_eq!((last.page, last.pdf_scroll_row), (3, 0));
    assert_eq!(viewport.slices.len(), 1);
    assert_eq!((viewport.slices[0].top, viewport.slices[0].rows), (0, 3));

    let short_view = Size::new(area.width, 4);
    let mut layout =
        DocumentLayout::new(short_view, cell, &[short_page; 2], Zoom::default(), false);
    assert_eq!(layout.viewport(first).slices.len(), 1);

    let next_row = layout.scroll(first, 1);
    let viewport = layout.viewport(next_row);
    assert_eq!(viewport.slices.len(), 2);
    assert_eq!((viewport.slices[1].top, viewport.slices[1].rows), (3, 1));

    let single = DocumentLayout::new(area, cell, &[short_page], Zoom::default(), false);
    let viewport = single.viewport(first);
    assert_eq!(viewport.slices.len(), 1);
    assert_eq!((viewport.slices[0].top, viewport.slices[0].rows), (0, 3));
}

#[test]
fn lower_page_keeps_its_pointer_anchor_across_a_gutter() {
    let pdf = load_fixture();
    let cell = FontSize::new(10, 20);
    let dimensions = pdf.document.dimensions();
    let area = VIEWPORT.as_size();
    let mut layout = DocumentLayout::new(area, cell, dimensions, Zoom::default(), false);
    let position = layout.scroll(ReadingPosition::default(), 11);
    let pointer = Position::new(10, 4);
    let hit = layout.viewport(position).hit(VIEWPORT, pointer).unwrap();
    assert_eq!(hit.key.page, 2);
    assert_eq!(layout.anchor_at(hit, pointer), position);

    let mut zoomed = DocumentLayout::new(area, cell, dimensions, Zoom::Percent(140), false);
    let anchored = zoomed.anchor_at(hit, pointer);
    let new_hit = zoomed.viewport(anchored).hit(VIEWPORT, pointer).unwrap();
    assert!(hit.still_under(new_hit));
}

#[test]
fn magnified_pan_reaches_either_edge_and_keeps_both_sides_of_the_seam_aligned() {
    let pdf = load_fixture();
    let cell = FontSize::new(10, 20);
    let zoom = Zoom::Percent(140);
    let area = VIEWPORT.as_size();

    for crop_in_worker in [false, true] {
        let mut layout =
            DocumentLayout::new(area, cell, pdf.document.dimensions(), zoom, crop_in_worker);
        let grid = layout.key(1).unwrap().cells;
        assert_eq!(grid.width, 28);

        layout.pan(1, i32::from(grid.width));
        let last_column = grid.width - area.width;
        let last_row = i32::from(grid.height) - 1;
        let position = layout.scroll(ReadingPosition::default(), last_row);
        let seam = layout.viewport(position);
        let [upper, lower] = seam.slices.as_slice() else {
            panic!("Expected two physical pages in the viewport");
        };

        for slice in [upper, lower] {
            let start = slice.key.crop.map_or(slice.left, |crop| crop.left);
            assert_eq!(start, last_column);
            assert_eq!(slice.area(VIEWPORT).width, VIEWPORT.width);
        }
        assert_eq!((upper.skip, upper.rows), (grid.height - 1, 1));
        assert_eq!((lower.skip, lower.top), (0, 2));

        let next = layout.scroll(position, 1);
        assert_eq!((next.page, next.pdf_scroll_row), (2, 0));
        assert_eq!(layout.scroll(next, -1), position);

        layout.pan(1, -i32::from(grid.width));
        let first = layout.viewport(position).slices[0];
        assert_eq!(first.key.crop.map_or(first.left, |crop| crop.left), 0);
    }
}

#[test]
fn repeated_wheel_ticks_keep_the_original_point_at_triple_scale() {
    let pdf = load_fixture();
    let mut terminal = new_terminal();
    let mut graphics = PageGraphics::for_test();
    let pointer = Position::new(1, 2);
    let mut position = ReadingPosition::default();

    settle_viewport(
        &mut terminal,
        &mut graphics,
        &pdf.document,
        VIEWPORT,
        position,
    );

    for _ in 0..10 {
        position = graphics.zoom_at(&pdf.document, pointer, true).unwrap();
        settle_viewport(
            &mut terminal,
            &mut graphics,
            &pdf.document,
            VIEWPORT,
            position,
        );
    }

    let view = graphics.displayed.as_ref().unwrap();
    assert_eq!(view.percent, 300);

    let slice = view.slices[0];
    // At triple scale the centers of source cells (1, 2) are in cells (4, 7).
    assert_eq!((slice.left + pointer.x, slice.skip + pointer.y), (4, 7));
}

#[test]
fn dragging_the_narrow_side_of_a_seam_can_restore_both_crops() {
    use crate::pdf::PageDimensions;

    let dimensions = [
        PageDimensions {
            height_over_width: 40.0,
        },
        PageDimensions {
            height_over_width: 1.0,
        },
    ];

    for crop_in_worker in [false, true] {
        let mut layout = DocumentLayout::new(
            VIEWPORT.as_size(),
            FontSize::new(10, 20),
            &dimensions,
            Zoom::Percent(200),
            crop_in_worker,
        );
        layout.pan(2, 8);
        let first = layout.key(1).unwrap().cells;
        assert!(first.width < VIEWPORT.width);

        let start = layout.scroll(ReadingPosition::default(), i32::from(first.height) - 2);
        let seam = layout.viewport(start);
        let lower_crop = |view: &super::layout::Viewport| {
            let lower = view.slices[1];
            lower.key.crop.map_or(lower.left, |crop| crop.left)
        };
        assert_eq!(lower_crop(&seam), 8);

        let pointer = Position::new(VIEWPORT.width / 2, 1);
        let hit = seam.hit(VIEWPORT, pointer).unwrap();
        assert_eq!(hit.key.page, 1);
        assert!(seam.hit(VIEWPORT, Position::ORIGIN).is_none());

        let mut drag = layout.begin_drag(hit, VIEWPORT, pointer).unwrap();
        let moved = Position::new(pointer.x + 1, pointer.y + 1);
        let position = layout.drag_to(&mut drag, moved).unwrap();
        assert_eq!(position.pdf_scroll_row + 1, start.pdf_scroll_row);
        assert_eq!(lower_crop(&layout.viewport(position)), 8);

        let restored = layout.drag_to(&mut drag, pointer).unwrap();
        assert_eq!(restored, start);
        assert_eq!(lower_crop(&layout.viewport(restored)), 8);
    }
}

#[test]
fn zoom_out_uses_the_visible_scale_and_never_enlarges_a_landscape_page() {
    use crate::pdf::PageDimensions;

    let cell = FontSize::new(10, 20);
    let area = Size::new(100, 25);
    let pages = [
        PageDimensions {
            height_over_width: 4.0,
        },
        PageDimensions {
            height_over_width: 0.5,
        },
    ];
    let layout = DocumentLayout::new(area, cell, &pages, Zoom::Percent(300), false);
    let visible = layout.viewport(ReadingPosition::default()).percent;
    let Zoom::Percent(smaller) = layout.step_zoom(1, false) else {
        panic!("One decrement from maximum should still be above whole-page fit");
    };
    assert_eq!(smaller + 20, visible);

    let portrait_zoom = Zoom::Percent(60);
    let layout = DocumentLayout::new(area, cell, &pages, portrait_zoom, false);
    assert!(layout.step_zoom(2, false) == portrait_zoom);
}

#[test]
fn scrolled_iterm_rows_stay_within_the_pane() {
    use super::terminal::PreparedPage;
    use ratatui_image::{
        protocol::{Protocol, iterm2::Iterm2},
        sliced::SlicedProtocol,
    };

    let area = Rect::new(2, 1, 6, 2);
    let row_size = Size::new(area.width, 1);
    let rows = (0..6)
        .map(|row| {
            Protocol::ITerm2(Iterm2 {
                data: format!("row-{row}"),
                size: row_size,
                is_tmux: false,
            })
        })
        .collect();

    let mut page = PreparedPage::Fixed {
        protocol: SlicedProtocol::Sliced(rows),
        fallback: Default::default(),
    };
    let mut terminal = new_terminal();
    terminal.draw(|frame| page.draw(frame, area, 2, 0)).unwrap();

    let buffer = terminal.backend().buffer();
    assert_eq!(buffer[(area.x, area.y)].symbol(), "row-2");
    assert_eq!(buffer[(area.x, area.y + 1)].symbol(), "row-3");
    assert_eq!(buffer[(area.x, area.bottom())].symbol(), " ");
}

#[test]
fn fallback_draws_both_image_only_pages_in_one_frame() {
    let pdf = load_fixture();
    let mut terminal = new_terminal();
    let mut graphics = PageGraphics::default();
    let position = ReadingPosition {
        pdf_scroll_row: 11,
        ..ReadingPosition::default()
    };

    wait_for_frame(&mut terminal, &mut graphics, &pdf.document, position);

    let buffer = terminal.backend().buffer();
    let Color::Rgb(red, green, blue) = buffer[(9, 1)].bg else {
        panic!("Missing red page")
    };
    assert!(red > green && red > blue, "Wrong upper page color");

    for column in 0..VIEWPORT.width {
        let cell = &buffer[(column, 3)];
        assert_eq!(cell.symbol(), " ");
        assert_eq!(cell.bg, Color::Reset);
    }

    let Color::Rgb(red, green, blue) = buffer[(9, 4)].bg else {
        panic!("Missing green page")
    };
    assert!(green > red && green > blue, "Wrong lower page color");
}

#[test]
fn citation_preview_only_paints_the_selected_page_even_when_two_fit() {
    let pdf = load_fixture();
    let mut terminal = Terminal::new(TestBackend::new(20, 40)).unwrap();
    let mut graphics = PageGraphics::default();

    for page in [1, 2, 1] {
        let deadline = Instant::now() + WAIT_FOR_RASTER;
        loop {
            terminal
                .draw(|frame| {
                    graphics.draw_citation(frame, frame.area(), &pdf.document, page);
                })
                .unwrap();

            if let Some(displayed) = &graphics.displayed {
                assert_eq!(displayed.slices.len(), 1);
                assert_eq!(displayed.slices[0].key.page, page);
                break;
            }

            assert!(
                Instant::now() < deadline,
                "Citation page {page} never rendered"
            );
            thread::sleep(POLL_INTERVAL);
        }
    }
}

#[test]
fn overlay_shows_cell_pixels_and_restores_the_same_native_images() {
    let pdf = load_fixture();
    let mut terminal = new_terminal();
    let mut graphics = PageGraphics::for_test();
    let position = ReadingPosition {
        pdf_scroll_row: 11,
        ..ReadingPosition::default()
    };

    wait_for_frame(&mut terminal, &mut graphics, &pdf.document, position);
    // The first frame contains the upload commands as well as the placeholders.
    wait_for_frame(&mut terminal, &mut graphics, &pdf.document, position);
    let native_pixels = terminal.backend().buffer().clone();
    let mut before = graphics
        .prepared
        .iter()
        .filter_map(|(_, page)| page.uploaded_id())
        .collect::<Vec<_>>();
    before.sort_unstable();
    assert_eq!(before.len(), 2);

    let dialog = Rect::new(5, 2, 10, 2);
    graphics.set_occluded(true);
    terminal
        .draw(|frame| {
            graphics.draw(frame, VIEWPORT, &pdf.document, position);
            frame.render_widget(Clear, dialog);
        })
        .unwrap();

    let buffer = terminal.backend().buffer();
    assert!(
        !buffer
            .content()
            .iter()
            .any(|cell| cell.symbol().contains(PLACEHOLDER))
    );
    assert_eq!(buffer[(5, 2)].symbol(), " ");
    assert!(matches!(buffer[(4, 2)].bg, Color::Rgb(..)));
    assert!(matches!(buffer[(15, 2)].bg, Color::Rgb(..)));

    let mut deletes = Vec::new();
    graphics.flush(&mut deletes).unwrap();
    assert!(deletes.is_empty());

    graphics.set_occluded(false);
    wait_for_frame(&mut terminal, &mut graphics, &pdf.document, position);
    assert_eq!(terminal.backend().buffer(), &native_pixels);
    let mut after = graphics
        .prepared
        .iter()
        .filter_map(|(_, page)| page.uploaded_id())
        .collect::<Vec<_>>();
    after.sort_unstable();
    assert_eq!(before, after);

    graphics.shutdown(&mut deletes).unwrap();
    let commands = String::from_utf8(deletes).unwrap();
    for id in before {
        assert!(commands.contains(&format!("i={id}")));
    }
}

#[test]
fn cold_target_keeps_the_last_view_until_ready_and_switching_clears_it() {
    let first = load_fixture();
    let second = load_fixture();
    let mut terminal = new_terminal();
    let mut graphics = PageGraphics::default();
    let home = ReadingPosition::default();
    wait_for_frame(&mut terminal, &mut graphics, &first.document, home);

    let last_page = ReadingPosition { page: 3, ..home };
    terminal
        .draw(|frame| {
            assert_eq!(
                graphics.draw(frame, VIEWPORT, &first.document, last_page),
                GraphicsStatus::Pdf
            );
            assert_eq!(graphics.displayed_position().unwrap().page, 1);
        })
        .unwrap();

    terminal
        .draw(|frame| {
            assert_eq!(
                graphics.draw(frame, VIEWPORT, &second.document, last_page),
                GraphicsStatus::Loading
            );
            assert_eq!(graphics.displayed_position(), None);
        })
        .unwrap();

    wait_for_frame(&mut terminal, &mut graphics, &second.document, last_page);
    assert_eq!(graphics.displayed_position().unwrap().page, 3);
}

#[test]
fn visible_pages_can_start_during_cancellation_without_queuing_every_turn() {
    let pdf = load_pdf(RETENTION_FIXTURE);
    let mut graphics = PageGraphics::for_test();
    let mut terminal = new_terminal();
    let home = ReadingPosition {
        page: 3,
        ..ReadingPosition::default()
    };

    wait_for_frame(&mut terminal, &mut graphics, &pdf.document, home);
    let displayed = graphics.displayed_position().unwrap();
    assert_eq!(graphics.jobs[0].key.page, 4);

    // Withhold polling to keep completions outstanding regardless of MuPDF speed.
    let seam = graphics.scroll(home, -1);
    schedule_without_polling(&mut graphics, &pdf.document, seam);
    assert!(graphics.jobs[0].is_cancelled());
    assert_eq!(graphics.jobs[1].key.page, 2);
    assert!(!graphics.jobs[1].is_cancelled());

    schedule_without_polling(&mut graphics, &pdf.document, seam);
    assert_eq!(graphics.jobs.len(), 2);
    assert!(!graphics.jobs[1].is_cancelled());

    for page in [7, 5, 8] {
        schedule_without_polling(
            &mut graphics,
            &pdf.document,
            ReadingPosition { page, ..home },
        );
        assert_eq!(graphics.jobs.len(), 2);
        assert!(graphics.jobs.iter().all(super::RasterJob::is_cancelled));
        assert_eq!(graphics.displayed_position(), Some(displayed));
    }

    let latest = ReadingPosition { page: 8, ..home };
    settle_viewport(
        &mut terminal,
        &mut graphics,
        &pdf.document,
        VIEWPORT,
        latest,
    );
    assert_eq!(graphics.displayed_position().unwrap().page, latest.page);
    assert!(graphics.failed.is_empty());
    assert!(!graphics.rasters.contains_key(&2));
    assert!(!graphics.rasters.contains_key(&4));

    graphics.shutdown(&mut Vec::new()).unwrap();
    assert!(!graphics.is_pending());
}

#[test]
fn tmux_keeps_the_previous_zoom_after_both_neighbors_finish() {
    let pdf = load_pdf(RETENTION_FIXTURE);
    let mut terminal = new_terminal();
    let mut graphics = PageGraphics::for_test();
    let super::GraphicsBackend::Kitty(backend) = &mut graphics.backend else {
        unreachable!();
    };
    backend.tmux = true;

    let home = ReadingPosition {
        page: 2,
        ..ReadingPosition::default()
    };
    settle_viewport(&mut terminal, &mut graphics, &pdf.document, VIEWPORT, home);

    let original = graphics.displayed.as_ref().unwrap().slices[0].key;
    let image = graphics.prepared.peek(&original).unwrap().uploaded_id();
    assert!(image.is_some());

    let zoomed = graphics.zoom(&pdf.document, home, true);
    settle_viewport(
        &mut terminal,
        &mut graphics,
        &pdf.document,
        VIEWPORT,
        zoomed,
    );

    let visible_and_neighbors = 3;
    assert!(graphics.prepared.len() <= visible_and_neighbors + super::PREPARED_HISTORY_PAGES);
    assert_eq!(
        graphics.prepared.peek(&original).unwrap().uploaded_id(),
        image
    );
}

#[test]
fn tmux_turn_to_a_staged_page_uses_visible_page_recovery() {
    let pdf = load_pdf(RETENTION_FIXTURE);
    let mut terminal = new_terminal();
    let mut graphics = PageGraphics::for_test();
    let home = ReadingPosition::default();
    settle_viewport(&mut terminal, &mut graphics, &pdf.document, VIEWPORT, home);

    let layout = graphics.layout.as_ref().unwrap();
    let next = layout.viewport(ReadingPosition { page: 2, ..home });
    graphics.staged_upload = Some(super::StagedUpload {
        key: next.slices[0].key,
        required: false,
        start_at: Instant::now(),
    });

    assert!(graphics.can_present(&next));
    assert!(graphics.staged_upload.is_none());
}

#[test]
fn tmux_ends_the_synchronized_frame_even_when_drawing_fails() {
    let mut wire = Vec::new();
    let result = super::sync_frame(&mut wire, true, |writer| {
        writer.extend_from_slice(b"frame");
        Err(std::io::Error::other("draw failed"))
    });

    assert!(result.is_err());
    let begin = b"\x1bPtmux;\x1b\x1b[?2026h\x1b\\";
    let end = b"\x1bPtmux;\x1b\x1b[?2026l\x1b\\";
    assert_eq!(wire, [begin.as_slice(), b"frame", end].concat());
}

#[test]
fn cached_page_turns_do_not_restart_the_same_prefetch() {
    let pdf = load_pdf(RETENTION_FIXTURE);
    let mut graphics = PageGraphics::for_test();
    let mut terminal = new_terminal();
    let first = ReadingPosition::default();
    let second = ReadingPosition { page: 2, ..first };

    settle_viewport(&mut terminal, &mut graphics, &pdf.document, VIEWPORT, first);

    // Page three leaves the neighbor list on each trip back to page one.
    for position in [second, first, second, first] {
        schedule_without_polling(&mut graphics, &pdf.document, position);

        assert_eq!(graphics.jobs.len(), 1);
        assert_eq!(graphics.jobs[0].key.page, 3);
        assert!(!graphics.jobs[0].is_cancelled());
    }
}

#[test]
fn preparing_another_width_does_not_block_a_missing_seam_page() {
    let pdf = load_pdf(RETENTION_FIXTURE);
    let mut graphics = PageGraphics::for_test();
    let mut terminal = new_terminal();
    let home = ReadingPosition {
        page: 4,
        ..ReadingPosition::default()
    };
    settle_viewport(&mut terminal, &mut graphics, &pdf.document, VIEWPORT, home);

    // Page three is ready at the original width. Page two has never been seen.
    let third = ReadingPosition { page: 3, ..home };
    let seam = graphics.scroll(third, -1);
    let narrower = Rect {
        width: VIEWPORT.width - 1,
        ..VIEWPORT
    };
    graphics.update_layout(narrower, &pdf.document, third.page);
    schedule_without_polling(&mut graphics, &pdf.document, third);
    assert_eq!(graphics.jobs[0].key.page, 3);

    graphics.update_layout(VIEWPORT, &pdf.document, seam.page);
    schedule_without_polling(&mut graphics, &pdf.document, seam);
    assert!(graphics.jobs[0].is_cancelled());
    assert_eq!(graphics.jobs[1].key.page, 2);
    assert!(!graphics.jobs[1].is_cancelled());
}

#[test]
fn returning_to_the_last_frame_prefetches_in_the_reversed_direction() {
    let pdf = load_pdf(RETENTION_FIXTURE);
    let mut graphics = PageGraphics::for_test();
    let mut terminal = new_terminal();
    let home = ReadingPosition {
        page: 3,
        ..ReadingPosition::default()
    };

    wait_for_frame(&mut terminal, &mut graphics, &pdf.document, home);

    // The skipped page is still a neighbor after reversing, but it must not
    // delay preparation of the previous page when both neighbors are cold.
    let next = ReadingPosition { page: 4, ..home };
    schedule_without_polling(&mut graphics, &pdf.document, next);
    schedule_without_polling(&mut graphics, &pdf.document, home);
    assert!(graphics.jobs.iter().all(super::RasterJob::is_cancelled));

    let deadline = Instant::now() + WAIT_FOR_RASTER;
    while graphics.is_pending() {
        assert!(Instant::now() < deadline, "Cancelled jobs did not finish");
        graphics.poll();
        thread::sleep(POLL_INTERVAL);
    }

    schedule_without_polling(&mut graphics, &pdf.document, home);
    assert_eq!(graphics.jobs.len(), 1);
    assert_eq!(graphics.jobs[0].key.page, 2);
    assert_eq!(graphics.displayed_position().unwrap().page, home.page);
}

fn schedule_without_polling(
    graphics: &mut PageGraphics,
    document: &PdfDocument,
    position: ReadingPosition,
) {
    let desired = graphics.layout.as_ref().unwrap().viewport(position);
    let candidates = graphics.candidate_pages(&desired);
    graphics.start_job(document, &desired, &candidates);
}

#[test]
fn failed_scroll_target_keeps_the_last_complete_frame() {
    let pdf = load_fixture();
    let mut terminal = new_terminal();
    let mut graphics = PageGraphics::default();
    let start = ReadingPosition::default();
    wait_for_frame(&mut terminal, &mut graphics, &pdf.document, start);
    let visible = terminal.backend().buffer().clone();
    let visible_position = graphics.displayed_position();

    let position = ReadingPosition { page: 3, ..start };
    let key = graphics
        .layout
        .as_ref()
        .unwrap()
        .key(position.page)
        .unwrap();
    graphics.failed.insert(key);
    terminal
        .draw(|frame| {
            assert_eq!(
                graphics.draw(frame, VIEWPORT, &pdf.document, position),
                GraphicsStatus::Failed
            );
        })
        .unwrap();

    assert_eq!(terminal.backend().buffer(), &visible);
    assert_eq!(graphics.displayed_position(), visible_position);
    assert_eq!(graphics.displayed_area, VIEWPORT);
    assert!(
        graphics.painted_area.is_empty(),
        "A failed turn disables pointer hits"
    );
    assert!(graphics.can_retry());
}

struct Fixture {
    _directory: tempfile::TempDir,
    document: PdfDocument,
}

fn load_fixture() -> Fixture {
    load_pdf(FIXTURE)
}

fn load_pdf(bytes: &[u8]) -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let id = PaperId::new("2501.01234", std::num::NonZeroU32::MIN);
    let path = directory.path().join(format!("{id}.pdf"));
    std::fs::write(path, bytes).unwrap();
    let cache = PdfCache::new(directory.path().to_owned());
    let document = cache.open(&id, "offline").unwrap();

    Fixture {
        _directory: directory,
        document,
    }
}

#[test]
fn reader_raster_grows_with_the_pane_and_reuses_resize_headroom() {
    let pdf = load_pdf(include_bytes!("../../tests/fixtures/rotated-crop.pdf"));
    let mut terminal = new_terminal();
    let mut graphics = PageGraphics::for_test();
    let cell = graphics.backend.cell();

    let mut resize = |width| {
        let area = Rect { width, ..VIEWPORT };
        settle_viewport(
            &mut terminal,
            &mut graphics,
            &pdf.document,
            area,
            ReadingPosition::default(),
        );

        Arc::clone(&graphics.rasters[&1])
    };

    let start = VIEWPORT.width / 2;
    let original = resize(start);
    assert_eq!(original.width(), u32::from(start * cell.width));

    let wider = resize(start + 1);
    assert!(wider.width() >= u32::from((start + 2) * cell.width));
    assert!(Arc::ptr_eq(&wider, &resize(start + 2)));

    let full = resize(VIEWPORT.width);
    assert_eq!(full.width(), u32::from(VIEWPORT.width * cell.width));
    assert!(Arc::ptr_eq(&full, &resize(start)));
}

#[test]
fn large_zoom_bounds_the_reader_bitmap_without_changing_page_proportions() {
    let graphics = PageGraphics::for_test();
    let portrait = Size::new(200, 200);
    let (width, height) = graphics.backend.reader_bounds(portrait);

    assert_eq!(height, raster::MAX_READER_EDGE_PIXELS);
    assert_eq!(width * 2, height);
}

#[test]
fn source_rasters_survive_neighbor_prefetch_and_new_widths() {
    let pdf = load_pdf(RETENTION_FIXTURE);
    let mut terminal = new_terminal();
    let mut graphics = PageGraphics::for_test();

    let first_slice = 2;
    let second_slice = 3;
    let cell = graphics.backend.cell();
    let layout = DocumentLayout::new(
        VIEWPORT.as_size(),
        cell,
        pdf.document.dimensions(),
        Default::default(),
        false,
    );
    let page_rows = u32::from(layout.key(first_slice).unwrap().cells.height);
    let position = ReadingPosition {
        page: first_slice,
        pdf_scroll_row: page_rows - 2,
        pdf_scroll_page_rows: page_rows,
    };

    settle_viewport(
        &mut terminal,
        &mut graphics,
        &pdf.document,
        VIEWPORT,
        position,
    );
    assert_eq!(graphics.displayed.as_ref().unwrap().slices.len(), 2);

    let first_source = graphics
        .rasters
        .get(&first_slice)
        .expect("first visible raster")
        .clone();
    let second_source = graphics
        .rasters
        .get(&second_slice)
        .expect("second visible raster")
        .clone();
    let seam_rasters = 4;
    assert_eq!(graphics.rasters.len(), seam_rasters);

    for width in (VIEWPORT.width / 2..VIEWPORT.width).rev() {
        let area = Rect { width, ..VIEWPORT };
        settle_viewport(&mut terminal, &mut graphics, &pdf.document, area, position);

        assert_eq!(graphics.displayed.as_ref().unwrap().slices.len(), 2);
        assert!(Arc::ptr_eq(
            &first_source,
            graphics.rasters.get(&first_slice).unwrap()
        ));
        assert!(Arc::ptr_eq(
            &second_source,
            graphics.rasters.get(&second_slice).unwrap()
        ));
        assert_eq!(graphics.rasters.len(), seam_rasters);
    }

    for page in 1..=pdf.document.page_count() {
        let position = ReadingPosition {
            page,
            ..ReadingPosition::default()
        };
        settle_viewport(
            &mut terminal,
            &mut graphics,
            &pdf.document,
            VIEWPORT,
            position,
        );

        let displayed = graphics.displayed.as_ref().unwrap();
        let neighbors = 2;
        let max_rasters = displayed.slices.len() + neighbors + super::PREPARED_HISTORY_PAGES;
        assert!(graphics.rasters.len() <= max_rasters);
    }
}

fn settle_viewport(
    terminal: &mut Terminal<TestBackend>,
    graphics: &mut PageGraphics,
    document: &PdfDocument,
    area: Rect,
    position: ReadingPosition,
) {
    let deadline = Instant::now() + WAIT_FOR_RASTER;

    loop {
        terminal
            .draw(|frame| {
                graphics.draw(frame, area, document, position);
            })
            .unwrap();

        let layout = graphics.layout.as_ref().unwrap();
        let desired = layout.viewport(position);
        let candidates = graphics.candidate_pages(&desired);
        if graphics.zoom_preview_until.is_none()
            && candidates.iter().all(|key| graphics.prepared.contains(key))
        {
            return;
        }

        assert!(
            Instant::now() < deadline,
            "Timed out preparing viewport and neighbors"
        );
        thread::sleep(POLL_INTERVAL);
    }
}

fn source(document: &PdfDocument, page: usize) -> PageSource {
    PageSource {
        pdf_path: Path::new(document.path()).to_owned(),
        page: NonZeroUsize::new(page).unwrap(),
    }
}

fn new_terminal() -> Terminal<TestBackend> {
    Terminal::new(TestBackend::new(VIEWPORT.width, VIEWPORT.height)).unwrap()
}

fn wait_for_frame(
    terminal: &mut Terminal<TestBackend>,
    graphics: &mut PageGraphics,
    document: &PdfDocument,
    position: ReadingPosition,
) {
    let deadline = Instant::now() + WAIT_FOR_RASTER;

    loop {
        let mut status = GraphicsStatus::Loading;
        terminal
            .draw(|frame| {
                status = graphics.draw(frame, VIEWPORT, document, position);
            })
            .unwrap();

        if status == GraphicsStatus::Pdf {
            return;
        }

        assert_eq!(status, GraphicsStatus::Loading);
        assert!(
            Instant::now() < deadline,
            "Timed out waiting for raster pixels"
        );
        thread::sleep(POLL_INTERVAL);
    }
}

#[test]
fn zoom_preview_uses_the_page_width_to_scale_both_axes() {
    let cell = FontSize::new(10, 20);
    let area = Size::new(80, 30);
    let letter = crate::pdf::PageDimensions {
        height_over_width: 11.0 / 8.5,
    };
    let original = DocumentLayout::new(area, cell, &[letter], Zoom::default(), false);
    let zoomed = DocumentLayout::new(area, cell, &[letter], Zoom::Percent(120), false);

    let mut slice = zoomed.viewport(ReadingPosition::default()).slices[0];
    slice.prepared_key = original.key(1).unwrap();
    assert_eq!(slice.prepared_key.cells, Size::new(80, 52));
    assert_eq!(slice.key.cells, Size::new(96, 63));

    // Row 60 at 120% is row 50 of the original, regardless of bottom padding.
    let height = u32::from(slice.prepared_key.cells.height) * u32::from(cell.height);
    assert_eq!(slice.source_row(60, height), 50 * u32::from(cell.height));
    assert_eq!(slice.source_row(slice.key.cells.height, height), height);
}

fn herdr_graphics() -> PageGraphics {
    let terminal = super::terminal::KittyTerminal {
        cell: FontSize::new(10, 20),
        tmux: false,
        compress: true,
        recovery_client: None,
    };

    PageGraphics::with_backend(super::GraphicsBackend::Herdr(terminal))
}

#[test]
fn herdr_holds_an_unuploaded_zoom_after_a_reversal_even_when_the_worker_finished() {
    let pdf = load_fixture();
    let mut terminal = new_terminal();
    let mut graphics = herdr_graphics();
    let home = ReadingPosition::default();
    settle_viewport(&mut terminal, &mut graphics, &pdf.document, VIEWPORT, home);
    graphics.flush(&mut Vec::new()).unwrap();

    // Return to the cached original before the first zoom finishes.
    let zoomed = graphics.zoom(&pdf.document, home, true);
    schedule_without_polling(&mut graphics, &pdf.document, zoomed);
    graphics.zoom(&pdf.document, zoomed, false);
    wait_for_frame(&mut terminal, &mut graphics, &pdf.document, home);

    let deadline = Instant::now() + WAIT_FOR_RASTER;
    while graphics.is_pending() {
        assert!(Instant::now() < deadline, "Zoom worker did not finish");
        graphics.poll();
        thread::sleep(POLL_INTERVAL);
    }

    let zoomed = graphics.zoom(&pdf.document, home, true);
    let desired = graphics.layout.as_ref().unwrap().viewport(zoomed);
    let target = desired.slices[0].key;
    assert!(graphics.prepared.contains(&target));

    // Exclude neighbor prefetch so the timer is the only pending work.
    terminal
        .draw(|frame| {
            graphics.draw_viewport(frame, VIEWPORT, &pdf.document, desired, &[target]);
        })
        .unwrap();
    assert!(graphics.jobs.is_empty());
    assert!(graphics.is_pending());

    let mut output = Vec::new();
    graphics.flush(&mut output).unwrap();
    let preview = String::from_utf8(output).unwrap();
    assert!(preview.contains("a=p,"));
    assert!(!preview.contains("a=t,"));

    // The timer alone must request a redraw, even with no remaining work.
    graphics.zoom_preview_until = Some(Instant::now());
    assert!(graphics.poll());
    wait_for_frame(&mut terminal, &mut graphics, &pdf.document, zoomed);

    let mut output = Vec::new();
    graphics.flush(&mut output).unwrap();
    assert!(String::from_utf8(output).unwrap().contains("a=t,"));
}

#[test]
fn herdr_previews_zoom_from_the_uploaded_page_until_the_latest_scale_is_ready() {
    let pdf = load_fixture();
    let mut terminal = new_terminal();
    let mut graphics = herdr_graphics();

    // Start two rows above the seam so both pages stay visible while zooming.
    let mut position = ReadingPosition {
        pdf_scroll_row: 12,
        ..ReadingPosition::default()
    };
    settle_viewport(
        &mut terminal,
        &mut graphics,
        &pdf.document,
        VIEWPORT,
        position,
    );
    graphics.flush(&mut Vec::new()).unwrap();
    let original_key = graphics.displayed.as_ref().unwrap().slices[0].key;
    let uploads = graphics.herdr_placements.clone();
    assert_eq!(uploads.len(), 2);

    // Don't poll between inputs. Even a fast worker must not hide a stale
    // placement or a preview that was mistakenly cached as the final page.
    for increase in [true, true, false] {
        position = graphics.zoom(&pdf.document, position, increase);
        graphics.pan(position.page, true);

        let desired = graphics.layout.as_ref().unwrap().viewport(position);
        let target = desired.slices[0].key;
        let candidates = graphics.candidate_pages(&desired);

        terminal
            .draw(|frame| {
                graphics.draw_viewport(frame, VIEWPORT, &pdf.document, desired, &candidates);
            })
            .unwrap();

        let mut output = Vec::new();
        graphics.flush(&mut output).unwrap();
        let commands = String::from_utf8(output).unwrap();
        assert!(commands.contains("a=p,"));
        assert!(!commands.contains("a=t,"));
        assert_eq!(graphics.herdr_placements.len(), uploads.len());

        for (placement, original) in graphics.herdr_placements.iter().zip(&uploads) {
            assert_eq!(placement.id, original.id);
        }

        let slice = graphics.displayed.as_ref().unwrap().slices[0];
        assert!(slice.left > 0);
        assert_eq!(slice.key, target);
        assert_eq!(slice.prepared_key, original_key);
        assert!(!graphics.prepared.contains(&target));
    }

    // Redrawing the same preview must not keep postponing the sharp upload.
    let deadline = graphics.zoom_preview_until.unwrap();
    let redraw = graphics.layout.as_ref().unwrap().viewport(position);
    assert!(graphics.zoom_preview(&redraw, false).is_some());
    assert_eq!(graphics.zoom_preview_until, Some(deadline));

    // A dialog hides the native layer. Restoring it must still use the
    // preview until the worker has delivered the new bitmap.
    graphics.set_occluded(true);
    graphics.flush(&mut Vec::new()).unwrap();
    assert!(graphics.herdr_placements.is_empty());

    graphics.set_occluded(false);
    graphics.flush(&mut Vec::new()).unwrap();
    assert_eq!(graphics.herdr_placements[0].id, uploads[0].id);

    settle_viewport(
        &mut terminal,
        &mut graphics,
        &pdf.document,
        VIEWPORT,
        position,
    );
    graphics.flush(&mut Vec::new()).unwrap();

    assert!(graphics.zoom_preview_until.is_none());
    let final_slice = graphics.displayed.as_ref().unwrap().slices[0];
    assert_eq!(final_slice.prepared_key, final_slice.key);
    assert!(final_slice.key.cells.width > original_key.cells.width);
    assert_ne!(graphics.herdr_placements[0].id, uploads[0].id);
}

#[test]
fn returning_to_the_previous_width_keeps_its_uploaded_bitmap() {
    let pdf = load_fixture();
    let mut terminal = new_terminal();
    let mut graphics = PageGraphics::for_test();
    let position = ReadingPosition::default();
    wait_for_frame(&mut terminal, &mut graphics, &pdf.document, position);

    let original = graphics.displayed.as_ref().unwrap().slices[0].key;
    let original_upload = graphics.prepared.get(&original).unwrap().uploaded_id();

    let narrower = Rect {
        width: VIEWPORT.width / 2,
        ..VIEWPORT
    };
    let deadline = Instant::now() + WAIT_FOR_RASTER;
    loop {
        terminal
            .draw(|frame| {
                graphics.draw(frame, narrower, &pdf.document, position);
            })
            .unwrap();

        if graphics.displayed.as_ref().unwrap().slices[0]
            .key
            .cells
            .width
            == narrower.width
        {
            break;
        }

        assert!(
            Instant::now() < deadline,
            "Timed out waiting for narrower raster"
        );
        thread::sleep(POLL_INTERVAL);
    }

    terminal
        .draw(|frame| {
            graphics.draw(frame, VIEWPORT, &pdf.document, position);
        })
        .unwrap();

    assert_eq!(graphics.displayed.as_ref().unwrap().slices[0].key, original);
    assert_eq!(
        graphics.prepared.get(&original).unwrap().uploaded_id(),
        original_upload
    );
}
