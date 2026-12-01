use ratatui::layout::{Rect, Size};
use ratatui_image::FontSize;

use crate::library::ReadingPosition;
use crate::pdf::PageDimensions;

use super::{raster::MAX_IMAGE_EDGE_PIXELS, terminal::coordinate_limit};

const FIT_WIDTH_PERCENT: u16 = 100;
const MAX_ZOOM_PERCENT: u16 = 300;
const ZOOM_STEP_PERCENT: u16 = 20;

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
    last_top: u64,
}

struct PageLayout {
    top: u64,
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
    pub(super) position: ReadingPosition,
    pub(super) percent: u16,
    pub(super) slices: Vec<PageSlice>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PageSlice {
    pub(super) key: PageKey,
    pub(super) top: u16,
    pub(super) skip: u16,
    pub(super) left: u16,
    pub(super) rows: u16,
}

impl DocumentLayout {
    pub(super) fn new(
        area: Size,
        font: FontSize,
        pages: &[PageDimensions],
        zoom: Zoom,
        crop_in_worker: bool,
    ) -> Self {
        let mut top = 0;
        let pages: Vec<_> = pages
            .iter()
            .map(|dimensions| {
                let page = PageLayout::new(top, area, font, *dimensions, zoom);
                top += u64::from(page.size.height);

                page
            })
            .collect();

        let final_page_top = pages.last().map_or(0, |page| page.top);
        let last_top = top
            .saturating_sub(u64::from(area.height))
            .max(final_page_top);

        Self {
            area,
            zoom,
            left_fraction: 0.0,
            crop_in_worker,
            pages,
            last_top,
        }
    }

    pub(super) fn scroll(&self, position: ReadingPosition, rows: i32) -> ReadingPosition {
        let target = self
            .offset(position)
            .saturating_add_signed(i64::from(rows))
            .min(self.last_top);

        self.position_at(target)
    }

    pub(super) fn viewport(&self, position: ReadingPosition) -> Viewport {
        let offset = self.offset(position);
        let position = self.position_at(offset);
        let bottom = offset + u64::from(self.area.height);
        let mut slices = Vec::new();

        for (index, page) in self.pages.iter().enumerate().skip(position.page - 1) {
            if page.top >= bottom {
                break;
            }

            let top = page.top.max(offset);
            let end = (page.top + u64::from(page.size.height)).min(bottom);
            slices.push(PageSlice {
                key: self.page_key(index, page),
                left: if self.crop_in_worker {
                    0
                } else {
                    self.left_column(page)
                },
                top: (top - offset) as u16,
                skip: (top - page.top) as u16,
                rows: (end - top) as u16,
            });
        }

        let percent = self.pages[position.page - 1].percent;
        Viewport {
            position,
            percent,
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

    pub(super) fn pan(&mut self, page_number: usize, columns: i16) {
        let page = self.page(page_number);
        let left = self.left_column(page).saturating_add_signed(columns);
        let max_left = page.size.width.saturating_sub(self.area.width);
        self.left_fraction = f64::from(left.min(max_left)) / f64::from(page.size.width);
    }

    pub(super) fn reset_pan(&mut self) {
        self.left_fraction = 0.0;
    }

    pub(super) fn restore_pan(&mut self, previous: &Self, page: usize) {
        self.left_fraction = previous.left_fraction;
        self.pan(page, 0);
    }

    fn offset(&self, position: ReadingPosition) -> u64 {
        let page_index = position.page.clamp(1, self.pages.len()) - 1;
        let page = &self.pages[page_index];
        let page_rows = u64::from(page.size.height);
        let mut local = u64::from(position.pdf_scroll_row);

        // Saved positions remember the old page height so reflow preserves the source region.
        if position.pdf_scroll_page_rows > 0 {
            local = (local * page_rows).div_euclid(u64::from(position.pdf_scroll_page_rows));
        }

        (page.top + local.min(page_rows - 1)).min(self.last_top)
    }

    fn position_at(&self, offset: u64) -> ReadingPosition {
        let index = self.pages.partition_point(|page| page.top <= offset) - 1;
        let page = &self.pages[index];

        ReadingPosition {
            page: index + 1,
            pdf_scroll_row: (offset - page.top) as u32,
            pdf_scroll_page_rows: u32::from(page.size.height),
        }
    }
}

impl PageSlice {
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
    fn new(top: u64, area: Size, font: FontSize, page: PageDimensions, zoom: Zoom) -> Self {
        let rows_per_column =
            page.height_over_width * f64::from(font.width) / f64::from(font.height);
        let grid_limit = coordinate_limit();
        let width_at_grid_height = (f64::from(grid_limit) / rows_per_column).floor() as u16;
        let max_width = grid_limit.min(width_at_grid_height.max(1));

        // Keep the existing fit-width baseline even on very wide terminals.
        let raster_columns = MAX_IMAGE_EDGE_PIXELS / u32::from(font.width);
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
            top,
            size: Size::new(width, height),
            percent,
            fit_percent,
        }
    }
}
