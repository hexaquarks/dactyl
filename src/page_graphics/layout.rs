use ratatui::layout::{Rect, Size};
use ratatui_image::FontSize;

use crate::library::ReadingPosition;
use crate::pdf::PageDimensions;

use super::{raster::MAX_IMAGE_EDGE_PIXELS, terminal::coordinate_limit};

pub(super) struct DocumentLayout {
    pub(super) area: Size,
    pages: Vec<PageLayout>,
    last_top: u64,
}

struct PageLayout {
    top: u64,
    size: Size,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct PageKey {
    pub(super) page: usize,
    pub(super) cells: Size,
}

#[derive(Clone, Debug)]
pub(super) struct Viewport {
    pub(super) position: ReadingPosition,
    pub(super) slices: Vec<PageSlice>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PageSlice {
    pub(super) key: PageKey,
    pub(super) top: u16,
    pub(super) skip: u16,
    pub(super) rows: u16,
}

impl DocumentLayout {
    pub(super) fn new(area: Size, font: FontSize, pages: &[PageDimensions]) -> Self {
        let mut top = 0;
        let pages: Vec<_> = pages
            .iter()
            .map(|dimensions| {
                let size = fit_page(area.width, font, *dimensions);
                let page = PageLayout { top, size };
                top += u64::from(size.height);

                page
            })
            .collect();

        let final_page_top = pages.last().map_or(0, |page| page.top);
        let last_top = top
            .saturating_sub(u64::from(area.height))
            .max(final_page_top);

        Self {
            area,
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
                key: PageKey {
                    page: index + 1,
                    cells: page.size,
                },
                top: (top - offset) as u16,
                skip: (top - page.top) as u16,
                rows: (end - top) as u16,
            });
        }

        Viewport { position, slices }
    }

    pub(super) fn key(&self, page: usize) -> Option<PageKey> {
        let layout = self.pages.get(page.checked_sub(1)?)?;
        Some(PageKey {
            page,
            cells: layout.size,
        })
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
        let width = self.key.cells.width.min(pane.width);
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

fn fit_page(columns: u16, font: FontSize, page: PageDimensions) -> Size {
    let max_page_cells = coordinate_limit();
    let rows_per_column = page.height_over_width * f64::from(font.width) / f64::from(font.height);
    let max_width_px = MAX_IMAGE_EDGE_PIXELS / u32::from(font.width);
    let max_columns_for_height = (f64::from(max_page_cells) / rows_per_column).floor() as u16;

    // Fit the width unless an exceptionally tall page would exceed the terminal's image grid.
    let width = columns
        .min(max_width_px as u16)
        .min(max_page_cells)
        .min(max_columns_for_height.max(1))
        .max(1);
    let rows = (f64::from(width) * rows_per_column).ceil() as u16;
    Size::new(width, rows.clamp(1, max_page_cells))
}
