use std::{
    io::Write,
    num::{NonZeroU32, NonZeroUsize},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

use image::{DynamicImage, GenericImageView};
use ratatui::{
    Terminal,
    backend::TestBackend,
    layout::{Rect, Size},
};
use ratatui_image::FontSize;

use super::{
    GraphicsStatus, PageGraphics, PageSource, PageViewport, RenderJob, RenderOutput, raster,
    render_view, terminal::KittyTerminal,
};

const FIXTURE: &[u8] = include_bytes!("../../tests/fixtures/graphics-pages.pdf");

#[test]
fn poppler_rasterizes_only_the_requested_physical_page() {
    let mut pdf = tempfile::NamedTempFile::new().unwrap();
    pdf.write_all(FIXTURE).unwrap();

    let first = PageSource::new(pdf.path(), NonZeroUsize::new(1).unwrap());
    let second = PageSource::new(pdf.path(), NonZeroUsize::new(2).unwrap());
    let cancelled = AtomicBool::new(false);

    let portrait = raster::render(&first, &cancelled).unwrap();
    let landscape = raster::render(&second, &cancelled).unwrap();

    assert!(portrait.height() > portrait.width());
    assert!(landscape.width() > landscape.height());
    assert!(portrait.height() <= raster::MAX_IMAGE_EDGE_PIXELS + 1);
    assert!(landscape.width() <= raster::MAX_IMAGE_EDGE_PIXELS + 1);

    let portrait_figure = portrait.get_pixel(portrait.width() / 2, portrait.height() / 2);
    let landscape_figure = landscape.get_pixel(landscape.width() / 2, landscape.height() / 2);
    assert!(portrait_figure[0] > portrait_figure[1]);
    assert!(landscape_figure[1] > landscape_figure[0]);
}

#[test]
fn invalid_page_fails_without_returning_another_page() {
    let mut pdf = tempfile::NamedTempFile::new().unwrap();
    pdf.write_all(FIXTURE).unwrap();

    let missing = PageSource::new(pdf.path(), NonZeroUsize::new(3).unwrap());
    let error = raster::render(&missing, &AtomicBool::new(false)).unwrap_err();

    assert!(error.to_string().contains("pdftoppm"));
}

#[test]
fn viewport_fits_width_scrolls_to_the_end_and_reflows_after_resize() {
    let font = FontSize::new(10, 20);
    let portrait = Size::new(400, 600);

    let top = raster::PageSlice::new(portrait, Size::new(20, 6), font, 0).unwrap();
    let bottom = raster::PageSlice::new(portrait, Size::new(20, 6), font, u32::MAX).unwrap();
    let resized = raster::PageSlice::new(portrait, Size::new(10, 12), font, u32::MAX).unwrap();

    assert_eq!(top.cells, Size::new(20, 6));
    assert_eq!(top.source_y, 0);
    assert_eq!(bottom.source_y + bottom.source_height, 600);
    assert_eq!(bottom.max_scroll_row, 9);
    assert_eq!(resized.cells, Size::new(10, 8));
    assert_eq!(resized.max_scroll_row, 0);
    assert_eq!(resized.source_height, 600);
}

#[test]
fn giant_viewports_have_a_bounded_graphics_canvas() {
    let font = FontSize::new(11, 23);
    let slice = raster::PageSlice::new(Size::new(800, 900), Size::new(u16::MAX, u16::MAX), font, 0)
        .unwrap();

    assert!(u32::from(slice.cells.width) * u32::from(font.width) <= raster::MAX_IMAGE_EDGE_PIXELS);
    assert!(
        u32::from(slice.cells.height) * u32::from(font.height) <= raster::MAX_IMAGE_EDGE_PIXELS
    );
}

#[test]
fn stale_images_and_failures_cannot_replace_a_new_page_or_size() {
    let first = test_viewport("a.pdf", 1, Size::new(30, 12));
    let other_paper = test_viewport("b.pdf", 1, Size::new(30, 12));
    let next_page = test_viewport("a.pdf", 2, Size::new(30, 12));
    let resized = test_viewport("a.pdf", 1, Size::new(10, 16));

    for replacement in [other_paper, next_page, resized] {
        let mut graphics = PageGraphics::with_terminal(Some(test_terminal()));
        graphics.set_viewport(Some(first.clone()));
        let send = pending_job(&mut graphics, &first);

        graphics.set_viewport(Some(replacement.clone()));
        send.send(Ok(test_render(&first))).unwrap();
        graphics.poll();

        assert!(
            graphics.prepared.is_none(),
            "obsolete image appeared for {replacement:?}"
        );

        let send = pending_job(&mut graphics, &first);
        send.send(Err("obsolete error".into())).unwrap();
        graphics.poll();

        assert!(
            graphics.failure.is_none(),
            "obsolete error appeared for {replacement:?}"
        );
    }
}

#[test]
fn a_job_cancelled_when_leaving_the_reader_cannot_appear_after_reopening() {
    let page = test_viewport("a.pdf", 1, Size::new(30, 12));
    let mut graphics = PageGraphics::with_terminal(Some(test_terminal()));
    graphics.set_viewport(Some(page.clone()));
    let send = pending_job(&mut graphics, &page);

    graphics.clear();
    graphics.set_viewport(Some(page.clone()));

    assert!(
        graphics
            .job
            .as_ref()
            .unwrap()
            .cancelled
            .load(Ordering::Relaxed)
    );

    send.send(Ok(test_render(&page))).unwrap();
    graphics.poll();

    assert!(graphics.prepared.is_none());
    assert!(!graphics.is_pending());
}

#[test]
fn revisiting_a_page_reuses_the_raster_after_page_turns_and_resize() {
    let wide = Size::new(30, 12);
    let narrow = Size::new(16, 15);
    let first = test_viewport("paper.pdf", 1, wide);
    let second = test_viewport("paper.pdf", 2, wide);
    let revisit = test_viewport("paper.pdf", 1, narrow);
    let mut graphics = PageGraphics::with_terminal(Some(test_terminal()));

    let first_raster = complete_page(&mut graphics, &first);
    complete_page(&mut graphics, &second);

    graphics.set_viewport(Some(revisit));
    graphics.start_job();
    let output = graphics
        .job
        .as_ref()
        .unwrap()
        .receive
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();

    assert!(Arc::ptr_eq(&first_raster, &output.raster));
}

#[test]
fn resizing_a_pending_page_keeps_one_raster_job() {
    let original = test_viewport("paper.pdf", 1, Size::new(30, 12));
    let resized = test_viewport("paper.pdf", 1, Size::new(16, 15));
    let mut graphics = PageGraphics::with_terminal(Some(test_terminal()));
    graphics.set_viewport(Some(original.clone()));
    let send = pending_job(&mut graphics, &original);

    graphics.set_viewport(Some(resized.clone()));
    graphics.start_job();
    let first_render = test_render(&original);
    let expected_raster = first_render.raster.clone();
    send.send(Ok(first_render)).unwrap();
    graphics.poll();

    assert!(graphics.prepared.is_none());

    graphics.start_job();
    let job = graphics.job.as_ref().unwrap();
    assert_eq!(job.viewport, resized);
    let output = job
        .receive
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();

    assert!(Arc::ptr_eq(&expected_raster, &output.raster));
}

#[test]
fn raster_cache_evicts_the_oldest_page_and_clears_for_a_new_pdf() {
    let area = Size::new(20, 10);
    let mut graphics = PageGraphics::with_terminal(Some(test_terminal()));

    for page in 1..=4 {
        complete_page(&mut graphics, &test_viewport("first.pdf", page, area));
    }

    assert_eq!(graphics.rasters.len(), 3);
    assert!(graphics.rasters.peek(&NonZeroUsize::MIN).is_none());

    graphics.set_viewport(Some(test_viewport("second.pdf", 4, area)));

    assert!(graphics.rasters.is_empty());
}

#[test]
fn toggle_returns_to_text_and_can_request_pdf_again() {
    let area = Rect::new(0, 0, 24, 8);
    let mut graphics = PageGraphics::with_terminal(Some(test_terminal()));
    let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
    let viewport = test_viewport("paper.pdf", 1, area.as_size());
    let page = Some((viewport.source.pdf_path.as_path(), viewport.source.page));

    graphics.set_viewport(Some(viewport.clone()));
    let send = pending_job(&mut graphics, &viewport);
    send.send(Ok(test_render(&viewport))).unwrap();
    terminal
        .draw(|frame| {
            assert_eq!(graphics.draw(frame, area, page, 0), GraphicsStatus::Pdf);
        })
        .unwrap();

    assert!(graphics.toggle());
    terminal
        .draw(|frame| {
            assert_eq!(graphics.draw(frame, area, page, 0), GraphicsStatus::Text);
        })
        .unwrap();

    assert!(graphics.toggle());
    terminal
        .draw(|frame| {
            assert_eq!(graphics.draw(frame, area, page, 0), GraphicsStatus::Loading);
        })
        .unwrap();
}

#[test]
fn unsupported_terminal_draws_text_without_starting_poppler() {
    let mut graphics = PageGraphics::default();
    let mut terminal = Terminal::new(TestBackend::new(24, 8)).unwrap();
    let pdf_path = Path::new("missing.pdf");

    terminal
        .draw(|frame| {
            let status = graphics.draw(
                frame,
                Rect::new(0, 0, 24, 8),
                Some((pdf_path, NonZeroUsize::new(1).unwrap())),
                0,
            );
            assert_eq!(status, GraphicsStatus::Text);
        })
        .unwrap();

    assert!(!graphics.is_pending());
}

#[test]
fn retiring_kitty_images_frees_only_dactyl_image_data() {
    let id = NonZeroU32::new(41).unwrap();
    let mut output = Vec::new();
    let mut graphics = PageGraphics::with_terminal(Some(test_terminal()));
    graphics.presented = Some(id);

    graphics.clear();
    graphics.flush_retired(&mut output).unwrap();

    let wire = String::from_utf8(output).unwrap();
    assert!(wire.contains("a=d"));
    assert!(wire.contains("d=I"));
    assert!(wire.contains("i=41"));
}

#[test]
fn cancellation_prevents_starting_poppler() {
    let missing = PageSource::new(Path::new("missing.pdf"), NonZeroUsize::new(1).unwrap());
    let error = raster::render(&missing, &AtomicBool::new(true)).unwrap_err();

    assert_eq!(error.kind(), std::io::ErrorKind::Interrupted);
}

fn test_terminal() -> KittyTerminal {
    KittyTerminal {
        cell: FontSize::new(10, 20),
        tmux: false,
        compress: false,
    }
}

fn test_viewport(path: &str, page: usize, area: Size) -> PageViewport {
    PageViewport {
        source: PageSource::new(Path::new(path), NonZeroUsize::new(page).unwrap()),
        area,
        scroll_row: 0,
    }
}

fn pending_job(
    graphics: &mut PageGraphics,
    viewport: &PageViewport,
) -> mpsc::Sender<Result<RenderOutput, String>> {
    let (send, receive) = mpsc::channel();

    graphics.job = Some(RenderJob {
        viewport: viewport.clone(),
        cancelled: Arc::new(AtomicBool::new(false)),
        receive,
        worker: None,
    });

    send
}

fn test_render(viewport: &PageViewport) -> RenderOutput {
    let image = Arc::new(DynamicImage::new_rgb8(40, 40));
    render_view(
        test_terminal(),
        viewport.clone(),
        Some(image),
        &AtomicBool::new(false),
    )
    .unwrap()
}

fn complete_page(graphics: &mut PageGraphics, viewport: &PageViewport) -> Arc<DynamicImage> {
    graphics.set_viewport(Some(viewport.clone()));
    let send = pending_job(graphics, viewport);
    let output = test_render(viewport);
    let raster = output.raster.clone();

    send.send(Ok(output)).unwrap();
    graphics.poll();

    raster
}
