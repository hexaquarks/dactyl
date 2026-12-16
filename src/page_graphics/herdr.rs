use std::{
    io::{self, Write},
    num::NonZeroU32,
};

use crossterm::{
    cursor::{MoveTo, RestorePosition, SavePosition},
    queue,
};
use flate2::{Compression, write::ZlibEncoder};
use image::{DynamicImage, Pixel, RgbaImage};
use kitty_graphics_protocol::{
    Action, Command as GraphicsCommand, Compression as KittyCompression, CursorPolicy,
    DeleteTarget, ImageFormat, TransmissionMedium,
};
use ratatui::layout::Rect;

use super::{layout::PageSlice, terminal::NO_PROTOCOL_REPLIES};

// Each physical page has at most one visible slice.
const PAGE_PLACEMENT_ID: u32 = 1;

pub(super) struct HerdrPage {
    id: NonZeroU32,
    pixels: (u32, u32),
    upload: String,
    uploaded: bool,
}

impl HerdrPage {
    pub(super) fn new(image: DynamicImage, compress: bool) -> io::Result<Self> {
        let id = rand::random::<NonZeroU32>();
        let pixels = (image.width(), image.height());
        let command = GraphicsCommand::builder()
            .action(Action::Transmit)
            .medium(TransmissionMedium::Direct)
            .format(ImageFormat::Rgba)
            .dimensions(pixels.0, pixels.1)
            .image_id(id.get())
            .quiet(NO_PROTOCOL_REPLIES);

        let (command, payload) = if compress {
            let payload = compress_page(image)?;
            (command.compression(KittyCompression::Zlib), payload)
        } else {
            (command, image.into_rgba8().into_raw())
        };

        let upload = command
            .build()
            .serialize_chunked(&payload)
            .map_err(io::Error::other)?;

        Ok(Self {
            id,
            pixels,
            upload: upload.collect(),
            uploaded: false,
        })
    }

    pub(super) fn uploaded_id(&self) -> Option<NonZeroU32> {
        self.uploaded.then_some(self.id)
    }

    pub(super) fn invalidate_upload(&mut self) {
        self.uploaded = false;
    }

    pub(super) fn upload(&mut self, writer: &mut impl Write) -> io::Result<()> {
        if !self.uploaded {
            writer.write_all(self.upload.as_bytes())?;
            self.uploaded = true;
        }
        Ok(())
    }

    pub(super) fn placement(&self, area: Rect, slice: PageSlice) -> HerdrPlacement {
        let pixel_x = |cell| u32::from(cell) * self.pixels.0 / u32::from(slice.key.cells.width);
        let x = pixel_x(slice.left);
        let width = (pixel_x(slice.left + area.width) - x).max(1);

        let y = slice
            .source_row(slice.skip, self.pixels.1)
            .min(self.pixels.1 - 1);
        let bottom = slice.source_row(slice.skip + area.height, self.pixels.1);
        let height = (bottom - y).max(1);

        HerdrPlacement {
            id: self.id,
            area,
            source: (x, y, width, height),
        }
    }
}

// Herdr needs RGBA for its native image path. Convert one scanline at a time
// so compression does not need a second full page alongside MuPDF's RGB data.
fn compress_page(image: DynamicImage) -> io::Result<Vec<u8>> {
    let image = image.into_rgb8();
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    let mut row = RgbaImage::new(image.width(), 1);

    for source in image.rows() {
        for (output, pixel) in row.pixels_mut().zip(source) {
            *output = pixel.to_rgba();
        }

        encoder.write_all(row.as_raw())?;
    }

    encoder.finish()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct HerdrPlacement {
    pub(super) id: NonZeroU32,
    area: Rect,
    source: (u32, u32, u32, u32),
}

impl HerdrPlacement {
    pub(super) fn show(self, writer: &mut impl Write) -> io::Result<()> {
        let (x, y, width, height) = self.source;
        // Kitty's default layer covers the cell raster when the outer terminal
        // renders the placement. The cells still show when the host drops Kitty packets.
        let command = GraphicsCommand::builder()
            .action(Action::Place)
            .image_id(self.id.get())
            .placement_id(PAGE_PLACEMENT_ID)
            .source_rect(x, y, width, height)
            .display_area(u32::from(self.area.width), u32::from(self.area.height))
            .cursor_policy(CursorPolicy::NoMove)
            .quiet(NO_PROTOCOL_REPLIES)
            .build();

        queue!(writer, SavePosition, MoveTo(self.area.x, self.area.y))?;
        let sequence = command.serialize(&[]).map_err(io::Error::other)?;
        writer.write_all(sequence.as_bytes())?;
        queue!(writer, RestorePosition)
    }

    pub(super) fn hide(self, writer: &mut impl Write) -> io::Result<()> {
        let command = GraphicsCommand::builder()
            .action(Action::Delete)
            .delete_target(DeleteTarget::ById { free_data: false })
            .image_id(self.id.get())
            .placement_id(PAGE_PLACEMENT_ID)
            .quiet(NO_PROTOCOL_REPLIES)
            .build();

        let sequence = command.serialize(&[]).map_err(io::Error::other)?;
        writer.write_all(sequence.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use flate2::read::ZlibDecoder;
    use image::{DynamicImage, Rgb, RgbImage};

    use super::compress_page;

    #[test]
    fn compressed_scanlines_preserve_the_rgba_upload() {
        let pixels = RgbImage::from_fn(3, 2, |x, y| Rgb([x as u8, y as u8, 255]));
        let image = DynamicImage::ImageRgb8(pixels);
        let expected = image.to_rgba8();

        let payload = compress_page(image).unwrap();
        let mut decoder = ZlibDecoder::new(payload.as_slice());
        let mut decoded = Vec::new();
        decoder.read_to_end(&mut decoded).unwrap();

        assert_eq!(decoded, expected.into_raw());
    }
}
