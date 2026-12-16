use std::ops::RangeInclusive;

use ratatui::layout::{Position, Rect, Size};
use ratatui_image::FontSize;

use crate::library::ReadingPosition;
use crate::pdf::PageDimensions;

use super::terminal::coordinate_limit;

pub(super) const MAX_FIT_WIDTH_PIXELS: u32 = 1600;

const FIT_WIDTH_PERCENT: u16 = 100;
const MAX_ZOOM_PERCENT: u16 = 300;
const ZOOM_STEP_PERCENT: u16 = 20;
const PAGE_GUTTER_ROWS: u64 = 1;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Zoom {
    Percent(u16),
    FitPage,
}

impl Default for Zoom {
    fn default() -> Self {
        Self::Percent(FIT_WIDTH_PERCENT)
    }
}

pub(super) struct DocumentLayout {
    pub(super) area: Size,
    pub(super) zoom: Zoom,
    // Fraction of the physical page width at the left edge of the viewport.
    left_fraction: f64,
    crop_in_worker: bool,
    pages: Vec<PageLayout>,
    scroll_origin: Option<(u64, ReadingPosition)>,
    last_content_top: u64,
    last_display_top: u64,
}

struct PageLayout {
    // Scroll and saved positions count only physical page rows.
    content_top: u64,
    display_top: u64,
    size: Size,
    percent: u16,
    fit_percent: u16,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct PageKey {
    pub(super) page: usize,
    pub(super) cells: Size,
    pub(super) crop: Option<ColumnCrop>,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct ColumnCrop {
    pub(super) left: u16,
    pub(super) width: u16,
}

#[derive(Clone, Debug)]
pub(super) struct Viewport {
    pub(super) size: Size,
    pub(super) requested_position: ReadingPosition,
    pub(super) position: ReadingPosition,
    pub(super) percent: u16,
    pub(super) slices: Vec<PageSlice>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PageSlice {
    // During zoom the terminal can show an earlier upload at the requested scale.
    pub(super) prepared_key: PageKey,
    pub(super) key: PageKey,
    pub(super) top: u16,
    pub(super) skip: u16,
    pub(super) left: u16,
    pub(super) rows: u16,
}

#[derive(Clone, Copy)]
pub(super) struct PageHit {
    pub(super) key: PageKey,
    cell: Position,
}

pub(super) struct PageDrag {
    page: usize,
    pointer: Position,
    left: i32,
    top: u64,
    vertical_bounds: RangeInclusive<u64>,
}

impl PageHit {
    fn cell_at_size(self, size: Size) -> Position {
        // Bitmap height scales with width. The last terminal row can contain padding.
        let scale = f64::from(size.width) / f64::from(self.key.cells.width);
        let scaled_center = |cell| ((f64::from(cell) + 0.5) * scale).floor() as u16;
        Position::new(
            scaled_center(self.cell.x),
            scaled_center(self.cell.y).min(size.height - 1),
        )
    }

    pub(super) fn still_under(self, hit: Self) -> bool {
        self.key.page == hit.key.page && self.cell_at_size(hit.key.cells) == hit.cell
    }
}

impl Viewport {
    // Save the source anchor of this frame. Converting the displayed row back
    // to the original page height on reopen can round down a second time.
    pub(super) fn resume_position(&self) -> ReadingPosition {
        if self.requested_position.pdf_scroll_page_rows == 0 {
            self.position
        } else {
            self.requested_position
        }
    }

    pub(super) fn hit(&self, area: Rect, point: Position) -> Option<PageHit> {
        for slice in &self.slices {
            let image = slice.area(area);
            if image.contains(point) {
                let left = slice.key.crop.map_or(slice.left, |crop| crop.left);
                let column = left + (point.x - image.x);
                let row = slice.skip + (point.y - image.y);

                return Some(PageHit {
                    key: slice.key,
                    cell: Position::new(column, row),
                });
            }
        }

        None
    }
}

impl DocumentLayout {
    pub(super) fn new(
        area: Size,
        font: FontSize,
        pages: &[PageDimensions],
        zoom: Zoom,
        crop_in_worker: bool,
    ) -> Self {
        let mut content_top = 0;
        let pages: Vec<_> = pages
            .iter()
            .enumerate()
            .map(|(index, dimensions)| {
                let display_top = content_top + index as u64 * PAGE_GUTTER_ROWS;
                let page = PageLayout::new(content_top, display_top, area, font, *dimensions, zoom);
                content_top += u64::from(page.size.height);

                page
            })
            .collect();

        let final_page_top = pages.last().map_or(0, |page| page.content_top);
        let last_content_top = content_top
            .saturating_sub(u64::from(area.height))
            .max(final_page_top);
        let gutter_rows = pages
            .last()
            .map_or(0, |page| page.display_top - page.content_top);

        Self {
            area,
            zoom,
            left_fraction: 0.0,
            crop_in_worker,
            pages,
            scroll_origin: None,
            last_content_top,
            last_display_top: last_content_top + gutter_rows,
        }
    }

    pub(super) fn scroll(&mut self, position: ReadingPosition, rows: i32) -> ReadingPosition {
        let current = self.content_offset(position);
        let target = current
            .saturating_add_signed(i64::from(rows))
            .min(self.last_content_top);

        // A taller viewport can temporarily clamp the final page. Scrolling
        // against that limit must not replace the original reading position.
        if target == current {
            return position;
        }

        // Several source rows can map to one row after reflow. Keep the exact
        // anchor so reversing back to that row undoes the entire scroll.
        if position.pdf_scroll_page_rows == 0 {
            self.scroll_origin = None;
        } else if self.scroll_origin.is_none() {
            self.scroll_origin = Some((current, position));
        }

        if let Some((offset, origin)) = self.scroll_origin
            && target == offset
        {
            return origin;
        }

        self.position_at(target, |page| page.content_top)
    }

    pub(super) fn position(&self, requested: ReadingPosition) -> ReadingPosition {
        self.position_at(self.content_offset(requested), |page| page.content_top)
    }

    pub(super) fn viewport(&self, requested_position: ReadingPosition) -> Viewport {
        let position = self.position(requested_position);
        let first_page = &self.pages[position.page - 1];
        let display_offset = first_page.display_top + u64::from(position.pdf_scroll_row);
        let bottom = display_offset + u64::from(self.area.height);
        let mut slices = Vec::new();

        for (index, page) in self.pages.iter().enumerate().skip(position.page - 1) {
            if page.display_top >= bottom {
                break;
            }

            let top = page.display_top.max(display_offset);
            let end = (page.display_top + u64::from(page.size.height)).min(bottom);
            let key = self.page_key(index, page);
            slices.push(PageSlice {
                key,
                prepared_key: key,
                left: if self.crop_in_worker {
                    0
                } else {
                    self.left_column(page)
                },
                top: (top - display_offset) as u16,
                skip: (top - page.display_top) as u16,
                rows: (end - top) as u16,
            });
        }

        Viewport {
            size: self.area,
            requested_position,
            position,
            percent: first_page.percent,
            slices,
        }
    }

    pub(super) fn key(&self, page: usize) -> Option<PageKey> {
        let index = page.checked_sub(1)?;
        Some(self.page_key(index, self.pages.get(index)?))
    }

    fn page_key(&self, index: usize, page: &PageLayout) -> PageKey {
        // Fixed protocols encode the visible width in the worker. Kitty placements
        // and half-block buffers can address any prepared column directly.
        let crop = (self.crop_in_worker && page.size.width > self.area.width).then(|| ColumnCrop {
            left: self.left_column(page),
            width: self.area.width,
        });

        PageKey {
            page: index + 1,
            cells: page.size,
            crop,
        }
    }

    fn left_column(&self, page: &PageLayout) -> u16 {
        let column = (self.left_fraction * f64::from(page.size.width)).round() as u16;
        column.min(page.size.width.saturating_sub(self.area.width))
    }

    fn page(&self, number: usize) -> &PageLayout {
        &self.pages[number.clamp(1, self.pages.len()) - 1]
    }

    pub(super) fn step_zoom(&self, page: usize, increase: bool) -> Zoom {
        let page = self.page(page);

        if increase {
            let larger = page.percent.saturating_add(ZOOM_STEP_PERCENT);
            return Zoom::Percent(larger.min(MAX_ZOOM_PERCENT));
        }

        // A scale carried over from a portrait page may already be smaller
        // than whole-page fit on the next landscape page.
        if page.percent <= page.fit_percent {
            return self.zoom;
        }

        let smaller = page.percent.saturating_sub(ZOOM_STEP_PERCENT);
        if smaller <= page.fit_percent {
            Zoom::FitPage
        } else {
            Zoom::Percent(smaller)
        }
    }

    fn anchored_offsets(&self, hit: PageHit, pointer: Position) -> (i32, u64) {
        let page = self.page(hit.key.page);
        let cell = hit.cell_at_size(page.size);
        let max_left = page.size.width.saturating_sub(self.area.width);
        let left = cell.x.saturating_sub(pointer.x).min(max_left);

        let top = (page.display_top + u64::from(cell.y)).saturating_sub(u64::from(pointer.y));
        (i32::from(left), top.min(self.last_display_top))
    }

    pub(super) fn anchor_at(&mut self, hit: PageHit, pointer: Position) -> ReadingPosition {
        let (left, top) = self.anchored_offsets(hit, pointer);
        self.set_left_column(hit.key.page, left);
        self.position_at(top, |page| page.display_top)
    }

    pub(super) fn begin_drag(&self, hit: PageHit, area: Rect, point: Position) -> Option<PageDrag> {
        let cells = hit.key.cells;
        if cells.width <= area.width && cells.height <= area.height {
            return None;
        }

        let pointer = Position::new(point.x - area.x, point.y - area.y);
        let (left, top) = self.anchored_offsets(hit, pointer);
        let page = self.page(hit.key.page);

        // Include the starting seam so reversing a drag can bring it back.
        // Within a single page, stop when its near or far edge reaches the viewport.
        let vertical_bounds = if page.size.height > self.area.height {
            let last = page.display_top + u64::from(page.size.height - self.area.height);
            page.display_top.min(top)..=last.max(top)
        } else {
            top..=top
        };

        Some(PageDrag {
            page: hit.key.page,
            pointer: point,
            left,
            top,
            vertical_bounds,
        })
    }

    pub(super) fn drag_to(
        &mut self,
        drag: &mut PageDrag,
        point: Position,
    ) -> Option<ReadingPosition> {
        if drag.pointer == point {
            return None;
        }

        self.scroll_origin = None;

        let columns = i32::from(drag.pointer.x) - i32::from(point.x);
        let rows = i64::from(drag.pointer.y) - i64::from(point.y);
        drag.pointer = point;

        drag.left = self.set_left_column(drag.page, drag.left + columns);
        drag.top = drag
            .top
            .saturating_add_signed(rows)
            .clamp(*drag.vertical_bounds.start(), *drag.vertical_bounds.end());
        Some(self.position_at(drag.top, |page| page.display_top))
    }

    pub(super) fn pan(&mut self, page_number: usize, columns: i32) {
        let left = i32::from(self.left_column(self.page(page_number))) + columns;
        self.set_left_column(page_number, left);
    }

    fn set_left_column(&mut self, page_number: usize, left: i32) -> i32 {
        let page = self.page(page_number);
        let max_left = page.size.width.saturating_sub(self.area.width);
        let left = left.clamp(0, i32::from(max_left));

        // A narrow page is centered. Keep the crop of any wider page sharing its viewport.
        if max_left > 0 {
            self.left_fraction = f64::from(left) / f64::from(page.size.width);
        }
        left
    }

    pub(super) fn reset_pan(&mut self) {
        self.left_fraction = 0.0;
    }

    pub(super) fn restore_pan(&mut self, previous: &Self, page: usize) {
        self.left_fraction = previous.left_fraction;
        let page = self.page(page);
        self.left_fraction = f64::from(self.left_column(page)) / f64::from(page.size.width);
    }

    fn content_offset(&self, position: ReadingPosition) -> u64 {
        let page_index = position.page.clamp(1, self.pages.len()) - 1;
        let page = &self.pages[page_index];
        let page_rows = u64::from(page.size.height);
        let mut local = u64::from(position.pdf_scroll_row);

        // Saved positions remember the old page height so reflow preserves the source region.
        if position.pdf_scroll_page_rows > 0 {
            local = (local * page_rows).div_euclid(u64::from(position.pdf_scroll_page_rows));
        }

        (page.content_top + local.min(page_rows - 1)).min(self.last_content_top)
    }

    fn position_at(&self, offset: u64, page_top: impl Fn(&PageLayout) -> u64) -> ReadingPosition {
        let index = self.pages.partition_point(|page| page_top(page) <= offset) - 1;
        let page = &self.pages[index];
        let page_rows = u64::from(page.size.height);

        // A pointer anchor can land on the gutter. Keep the preceding page's
        // last row visible so the viewport and saved position start on paper.
        let row = (offset - page_top(page)).min(page_rows - 1);

        ReadingPosition {
            page: index + 1,
            pdf_scroll_row: row as u32,
            pdf_scroll_page_rows: page_rows as u32,
        }
    }
}

impl PageSlice {
    // Both axes scale with page width. Scaling by the rounded row counts
    // instead would stretch the bottom padding and move text as zoom settles.
    pub(super) fn source_row(self, row: u16, bitmap_height: u32) -> u32 {
        let source = self.prepared_key.cells;
        let target = self.key.cells;
        let numerator = u64::from(row) * u64::from(bitmap_height) * u64::from(source.width);
        let denominator = u64::from(source.height) * u64::from(target.width);

        (numerator / denominator).min(u64::from(bitmap_height)) as u32
    }

    pub(super) fn area(self, pane: Rect) -> Rect {
        let image_width = self
            .key
            .crop
            .map_or(self.key.cells.width, |crop| crop.width);
        let width = image_width.saturating_sub(self.left).min(pane.width);
        let gutter = (pane.width - width) / 2;
        let remaining = pane.height.saturating_sub(self.top);

        Rect::new(
            pane.x + gutter,
            pane.y + self.top.min(pane.height),
            width,
            self.rows.min(remaining),
        )
    }
}

impl PageLayout {
    fn new(
        content_top: u64,
        display_top: u64,
        area: Size,
        font: FontSize,
        page: PageDimensions,
        zoom: Zoom,
    ) -> Self {
        let rows_per_column =
            page.height_over_width * f64::from(font.width) / f64::from(font.height);
        let grid_limit = coordinate_limit();
        let width_at_grid_height = (f64::from(grid_limit) / rows_per_column).floor() as u16;
        let max_width = grid_limit.min(width_at_grid_height.max(1));

        // Keep the existing fit-width baseline even on very wide terminals.
        let raster_columns = MAX_FIT_WIDTH_PIXELS / u32::from(font.width);
        let fit_width = area.width.min(raster_columns as u16).clamp(1, max_width);
        let width_at_pane_height = (f64::from(area.height) / rows_per_column).floor() as u16;
        let whole_page_width = width_at_pane_height.clamp(1, fit_width);

        let percent_of_fit_width = |width| {
            (f64::from(width) * f64::from(FIT_WIDTH_PERCENT) / f64::from(fit_width)).round() as u16
        };
        let fit_percent = percent_of_fit_width(whole_page_width).max(1);

        let (width, percent) = match zoom {
            Zoom::FitPage => (whole_page_width, fit_percent),
            Zoom::Percent(requested) => {
                let columns =
                    f64::from(fit_width) * f64::from(requested) / f64::from(FIT_WIDTH_PERCENT);
                let width = (columns.round() as u16).clamp(1, max_width);
                (width, requested.min(percent_of_fit_width(max_width)))
            }
        };

        let max_rows = if zoom == Zoom::FitPage {
            area.height.min(grid_limit)
        } else {
            grid_limit
        };
        let height = ((f64::from(width) * rows_per_column).ceil() as u16).clamp(1, max_rows);

        Self {
            content_top,
            display_top,
            size: Size::new(width, height),
            percent,
            fit_percent,
        }
    }
}
