//! The guest's screen as RGBA pixels, and which part of it changed.

use super::{Error, Rect, Result};

/// The largest screen taken: 8K.
pub const MAX_WIDTH: u16 = 7680;
pub const MAX_HEIGHT: u16 = 4320;

pub struct Framebuffer {
    pub width: u16,
    pub height: u16,
    /// Four bytes per pixel, red, green, blue, alpha, row after row.
    pub pixels: Vec<u8>,
    dirty: Option<Rect>,
}

impl Framebuffer {
    pub fn new(width: u16, height: u16) -> Result<Framebuffer> {
        check_size(width, height)?;
        Ok(Framebuffer {
            width,
            height,
            pixels: vec![0; usize::from(width) * usize::from(height) * 4],
            dirty: None,
        })
    }

    /// Changes the size; the whole screen is then dirty.
    pub fn resize(&mut self, width: u16, height: u16) -> Result<()> {
        check_size(width, height)?;
        self.width = width;
        self.height = height;
        self.pixels.clear();
        self.pixels
            .resize(usize::from(width) * usize::from(height) * 4, 0);
        self.dirty = Some(Rect {
            x: 0,
            y: 0,
            w: width,
            h: height,
        });
        Ok(())
    }

    /// Copies a row-by-row block of BGRX pixels (as the server sends them)
    /// into `rect`, as RGBA.
    #[cfg(test)]
    pub fn put_bgrx(&mut self, rect: Rect, bgrx: &[u8]) -> Result<()> {
        self.check(rect)?;
        let row_bytes = usize::from(rect.w) * 4;
        if bgrx.len() != row_bytes * usize::from(rect.h) {
            return Err(Error::Protocol(
                "pixels that do not fill their rectangle".into(),
            ));
        }
        for (row, from) in bgrx.chunks_exact(row_bytes.max(1)).enumerate() {
            self.put_row(rect.x, rect.y + row as u16, from);
        }
        self.mark(rect);
        Ok(())
    }

    /// One row of BGRX pixels at (`x`, `y`); the caller has checked it fits.
    pub(super) fn put_row(&mut self, x: u16, y: u16, bgrx: &[u8]) {
        let start = (usize::from(y) * usize::from(self.width) + usize::from(x)) * 4;
        let to = &mut self.pixels[start..start + bgrx.len()];
        for (out, px) in to
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(bgrx.as_chunks::<4>().0)
        {
            *out = [px[2], px[1], px[0], 255];
        }
    }

    pub(super) fn mark(&mut self, rect: Rect) {
        if rect.w == 0 || rect.h == 0 {
            return;
        }
        self.dirty = Some(match self.dirty {
            Some(d) => d.union(rect),
            None => rect,
        });
    }

    /// Copies the `rect`-sized area at (`src_x`, `src_y`) to `rect`. The two
    /// may overlap.
    pub fn copy_rect(&mut self, rect: Rect, src_x: u16, src_y: u16) -> Result<()> {
        self.check(rect)?;
        self.check(Rect {
            x: src_x,
            y: src_y,
            ..rect
        })?;
        let stride = usize::from(self.width) * 4;
        let row_bytes = usize::from(rect.w) * 4;
        // Rows are copied bottom up when moving down, so a row is never read
        // after it has been written; copy_within handles overlap in a row.
        let rows: Box<dyn Iterator<Item = u16>> = if rect.y > src_y {
            Box::new((0..rect.h).rev())
        } else {
            Box::new(0..rect.h)
        };
        for row in rows {
            let from = usize::from(src_y + row) * stride + usize::from(src_x) * 4;
            let to = usize::from(rect.y + row) * stride + usize::from(rect.x) * 4;
            self.pixels.copy_within(from..from + row_bytes, to);
        }
        self.mark(rect);
        Ok(())
    }

    /// The part changed since the last `take_dirty`.
    #[cfg(test)]
    pub fn dirty(&self) -> Option<Rect> {
        self.dirty
    }

    pub fn take_dirty(&mut self) -> Option<Rect> {
        self.dirty.take()
    }

    /// `Error::Protocol` unless `rect` lies on the screen.
    pub fn check(&self, rect: Rect) -> Result<()> {
        let right = u32::from(rect.x) + u32::from(rect.w);
        let bottom = u32::from(rect.y) + u32::from(rect.h);
        if right > u32::from(self.width) || bottom > u32::from(self.height) {
            return Err(Error::Protocol(format!(
                "a rectangle outside the {}x{} screen",
                self.width, self.height
            )));
        }
        Ok(())
    }
}

pub fn check_size(width: u16, height: u16) -> Result<()> {
    if width == 0 || height == 0 || width > MAX_WIDTH || height > MAX_HEIGHT {
        return Err(Error::Protocol(format!("a {width}x{height} screen")));
    }
    Ok(())
}
