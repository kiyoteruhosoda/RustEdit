//! Pixel coordinate system (spec §3.1). Everything is an integer (P3).

/// Physical pixel position. Input to Direct2D (spec §3.1).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct PixelPos {
    pub x: i32,
    pub y: i32,
}

/// Client coordinates. For mouse hit testing (spec §3.1).
/// Distinguished from `PixelPos` by a newtype so that mixing them is a compile error.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct ClientPos {
    pub x: i32,
    pub y: i32,
}

/// Integer pixel rectangle.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct PixelRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl PixelRect {
    #[must_use]
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> PixelRect {
        PixelRect { x, y, w, h }
    }

    #[must_use]
    pub fn right(&self) -> i32 {
        self.x + self.w
    }

    #[must_use]
    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }

    #[must_use]
    pub fn contains(&self, p: ClientPos) -> bool {
        p.x >= self.x && p.x < self.right() && p.y >= self.y && p.y < self.bottom()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }
}

/// 32-bit RGBA color.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    #[must_use]
    pub const fn rgb(r: u8, g: u8, b: u8) -> Rgba {
        Rgba { r, g, b, a: 255 }
    }

    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Rgba {
        Rgba { r, g, b, a }
    }
}

/// Line style.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum LineKind {
    Solid,
    Dash,
    Wave,
}
