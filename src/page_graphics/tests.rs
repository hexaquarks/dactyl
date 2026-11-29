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
    layout::{Rect, Size},
    style::Color,
    widgets::Clear,
};
use ratatui_image::FontSize;

use crate::{
    library::ReadingPosition,
    paper::PaperId,
    pdf::{PdfCache, PdfDocument},
};

use super::{GraphicsStatus, PageGraphics, layout::DocumentLayout, raster, worker::PageSource};

const FIXTURE: &[u8] = include_bytes!("../../tests/fixtures/continuous-pages.pdf");
const RETENTION_FIXTURE: &[u8] = include_bytes!("../../tests/fixtures/raster-retention.pdf");
const VIEWPORT: Rect = Rect::new(0, 0, 20, 6);
const WAIT_FOR_RASTER: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(5);
const PLACEHOLDER: char = '\u{10eeee}';

#[test]
fn poppler_rasterizes_only_the_requested_physical_page() {
    let pdf = load_fixture();
    let portrait = raster::render(&source(&pdf.document, 1), &AtomicBool::new(false)).unwrap();
    let landscape = raster::render(&source(&pdf.document, 2), &AtomicBool::new(false)).unwrap();

    assert!(portrait.height() > portrait.width());
    assert!(landscape.width() > landscape.height());
    assert!(portrait.height() <= raster::MAX_IMAGE_EDGE_PIXELS + 1);
    assert!(landscape.width() <= raster::MAX_IMAGE_EDGE_PIXELS + 1);

    let red = portrait.get_pixel(portrait.width() / 2, portrait.height() / 2);
    let green = landscape.get_pixel(landscape.width() / 2, landscape.height() / 2);
    assert!(red[0] > red[1]);
    assert!(green[1] > green[0]);
    assert!(pdf.document.pages().iter().all(String::is_empty));
}

#[test]
fn failed_or_cancelled_render_cannot_return_another_pages_pixels() {
    let pdf = load_fixture();
    let missing = source(&pdf.document, 4);
    let error = raster::render(&missing, &AtomicBool::new(false)).unwrap_err();
    assert!(error.to_string().contains("pdftoppm"));

    let cancelled = raster::render(&missing, &AtomicBool::new(true)).unwrap_err();
    assert_eq!(cancelled.kind(), std::io::ErrorKind::Interrupted);
}

#[test]
fn scroll_keeps_source_position_on_resize_and_reverses_across_the_seam() {
    let pdf = load_fixture();
    let cell = FontSize::new(10, 20);
    let layout = DocumentLayout::new(VIEWPORT.as_size(), cell, pdf.document.dimensions());
    let position = layout.scroll(ReadingPosition::default(), 11);
    let seam = layout.viewport(position);

    assert_eq!(seam.position.page, 1);
    assert_eq!(seam.slices.len(), 2);
    assert_eq!((seam.slices[0].skip, seam.slices[0].rows), (11, 3));
    assert_eq!((seam.slices[1].top, seam.slices[1].rows), (3, 3));

    let next = layout.scroll(position, 3);
    assert_eq!(next.page, 2);
    assert_eq!(next.pdf_scroll_row, 0);
    assert_eq!(layout.scroll(next, -3), position);

    let narrow = DocumentLayout::new(Size::new(10, 6), cell, pdf.document.dimensions());
    let resized = narrow.viewport(position);
    assert_eq!(resized.position.page, position.page);
    assert_eq!(resized.position.pdf_scroll_row, 5);
    assert_eq!(layout.viewport(position).position, position);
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

    let Color::Rgb(red, green, blue) = buffer[(9, 4)].bg else {
        panic!("Missing green page")
    };
    assert!(green > red && green > blue, "Wrong lower page color");
}

#[test]
fn overlay_keeps_uncovered_placeholders_and_the_same_uploaded_ids() {
    let pdf = load_fixture();
    let mut terminal = new_terminal();
    let mut graphics = PageGraphics::for_test();
    let position = ReadingPosition {
        pdf_scroll_row: 11,
        ..ReadingPosition::default()
    };

    wait_for_frame(&mut terminal, &mut graphics, &pdf.document, position);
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
    assert!(buffer[(4, 2)].symbol().contains(PLACEHOLDER));
    assert!(!buffer[(5, 2)].symbol().contains(PLACEHOLDER));
    let beside_dialog = buffer[(15, 2)].symbol();
    assert!(beside_dialog.contains(PLACEHOLDER));
    assert_eq!(beside_dialog.chars().count(), 4);

    let mut deletes = Vec::new();
    graphics.flush_retired(&mut deletes).unwrap();
    assert!(deletes.is_empty());

    graphics.set_occluded(false);
    wait_for_frame(&mut terminal, &mut graphics, &pdf.document, position);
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
fn source_rasters_survive_neighbor_prefetch_and_new_widths() {
    let pdf = load_pdf(RETENTION_FIXTURE);
    let mut terminal = new_terminal();
    let mut graphics = PageGraphics::for_test();

    let first_slice = 2;
    let second_slice = 3;
    let cell = graphics.backend.cell();
    let layout = DocumentLayout::new(VIEWPORT.as_size(), cell, pdf.document.dimensions());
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
        let candidates = graphics.candidate_pages(layout, &desired);
        if candidates.iter().all(|key| graphics.prepared.contains(key)) {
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
