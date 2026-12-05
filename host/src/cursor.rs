//! Drawing the mouse pointer. Desktop Duplication hands over the desktop
//! without the pointer, plus the pointer's shape and position separately.
//! The rules follow DXGI_OUTDUPL_POINTER_SHAPE_TYPE.

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    /// 1 bpp: an AND mask on top of an XOR mask, each `height` rows.
    Monochrome,
    /// 32 bpp BGRA with straight alpha.
    Color,
    /// 32 bpp BGRA; alpha 0 replaces the screen pixel, alpha 0xFF XORs it.
    MaskedColor,
}

#[derive(Debug, Clone)]
pub struct Shape {
    pub kind: Kind,
    pub width: u32,
    /// Visible height (a monochrome shape's buffer holds twice as many rows).
    pub height: u32,
    pub pitch: u32,
    pub data: Vec<u8>,
}

/// The part of the pointer that lands on the screen: `w`×`h` pixels at
/// (`x`, `y`) on the screen, starting at (`ox`, `oy`) in the pointer image.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Clip {
    pub x: u32,
    pub y: u32,
    pub ox: u32,
    pub oy: u32,
    pub w: u32,
    pub h: u32,
}

/// Where a `width`×`height` pointer at (`px`, `py`) lands on a
/// `screen_w`×`screen_h` screen; `None` if it's entirely off screen.
pub fn clip(
    px: i32,
    py: i32,
    width: u32,
    height: u32,
    screen_w: u32,
    screen_h: u32,
) -> Option<Clip> {
    let (px, py) = (i64::from(px), i64::from(py));
    let x0 = px.max(0);
    let y0 = py.max(0);
    let x1 = (px + i64::from(width)).min(i64::from(screen_w));
    let y1 = (py + i64::from(height)).min(i64::from(screen_h));
    (x1 > x0 && y1 > y0).then(|| Clip {
        x: x0 as u32,
        y: y0 as u32,
        ox: (x0 - px) as u32,
        oy: (y0 - py) as u32,
        w: (x1 - x0) as u32,
        h: (y1 - y0) as u32,
    })
}

/// Draws the clipped pointer into `dst`: the `c.w`×`c.h` BGRA screen pixels
/// under it, rows `dst_pitch` bytes apart.
pub fn draw(shape: &Shape, c: &Clip, dst: &mut [u8], dst_pitch: usize) {
    let pitch = shape.pitch as usize;
    for row in 0..c.h as usize {
        let sy = c.oy as usize + row;
        for col in 0..c.w as usize {
            let sx = c.ox as usize + col;
            let d = &mut dst[row * dst_pitch + col * 4..][..4];
            match shape.kind {
                Kind::Color => {
                    let s = &shape.data[sy * pitch + sx * 4..][..4];
                    let a = u32::from(s[3]);
                    for i in 0..3 {
                        d[i] =
                            ((u32::from(s[i]) * a + u32::from(d[i]) * (255 - a) + 127) / 255) as u8;
                    }
                }
                Kind::MaskedColor => {
                    let s = &shape.data[sy * pitch + sx * 4..][..4];
                    for i in 0..3 {
                        d[i] = if s[3] == 0 { s[i] } else { d[i] ^ s[i] };
                    }
                }
                Kind::Monochrome => {
                    let bit = 0x80u8 >> (sx % 8);
                    let and = shape.data[sy * pitch + sx / 8] & bit != 0;
                    let xor = shape.data[(sy + shape.height as usize) * pitch + sx / 8] & bit != 0;
                    for v in &mut d[..3] {
                        *v = if and { *v } else { 0 } ^ if xor { 0xff } else { 0 };
                    }
                }
            }
            d[3] = 0xff;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_inside_and_at_edges() {
        let inside = clip(10, 20, 32, 32, 100, 100).unwrap();
        assert_eq!(
            inside,
            Clip {
                x: 10,
                y: 20,
                ox: 0,
                oy: 0,
                w: 32,
                h: 32
            }
        );
        let top_left = clip(-5, -8, 32, 32, 100, 100).unwrap();
        assert_eq!(
            top_left,
            Clip {
                x: 0,
                y: 0,
                ox: 5,
                oy: 8,
                w: 27,
                h: 24
            }
        );
        let bottom_right = clip(90, 95, 32, 32, 100, 100).unwrap();
        assert_eq!((bottom_right.w, bottom_right.h), (10, 5));
        assert!(clip(100, 0, 32, 32, 100, 100).is_none());
        assert!(clip(-32, 0, 32, 32, 100, 100).is_none());
    }

    #[test]
    fn color_blends_by_alpha() {
        let shape = Shape {
            kind: Kind::Color,
            width: 2,
            height: 1,
            pitch: 8,
            data: vec![255, 255, 255, 255, 255, 255, 255, 0],
        };
        let mut dst = vec![10, 20, 30, 0, 10, 20, 30, 0];
        draw(&shape, &clip(0, 0, 2, 1, 2, 1).unwrap(), &mut dst, 8);
        assert_eq!(dst, [255, 255, 255, 255, 10, 20, 30, 255]);
    }

    #[test]
    fn masked_color_replaces_or_xors() {
        let shape = Shape {
            kind: Kind::MaskedColor,
            width: 2,
            height: 1,
            pitch: 8,
            data: vec![1, 2, 3, 0, 0xff, 0xff, 0xff, 0xff],
        };
        let mut dst = vec![50, 50, 50, 0, 0x0f, 0xf0, 0x00, 0];
        draw(&shape, &clip(0, 0, 2, 1, 2, 1).unwrap(), &mut dst, 8);
        assert_eq!(dst, [1, 2, 3, 255, 0xf0, 0x0f, 0xff, 255]);
    }

    #[test]
    fn monochrome_and_then_xor() {
        // 4 pixels wide, 1 row: AND = 1,1,0,0  XOR = 0,1,0,1
        // -> screen, inverted screen, black, white
        let shape = Shape {
            kind: Kind::Monochrome,
            width: 4,
            height: 1,
            pitch: 1,
            data: vec![0b1100_0000, 0b0101_0000],
        };
        let mut dst = vec![0x40; 16];
        draw(&shape, &clip(0, 0, 4, 1, 4, 1).unwrap(), &mut dst, 16);
        assert_eq!(&dst[0..4], [0x40, 0x40, 0x40, 0xff]);
        assert_eq!(&dst[4..8], [0xbf, 0xbf, 0xbf, 0xff]);
        assert_eq!(&dst[8..12], [0, 0, 0, 0xff]);
        assert_eq!(&dst[12..16], [0xff, 0xff, 0xff, 0xff]);
    }

    #[test]
    fn draws_only_the_clipped_part() {
        // A 2x2 opaque white pointer hanging off the left edge by one pixel.
        let shape = Shape {
            kind: Kind::Color,
            width: 2,
            height: 2,
            pitch: 8,
            data: vec![255; 16],
        };
        let c = clip(-1, 0, 2, 2, 4, 4).unwrap();
        let mut dst = vec![0u8; 8]; // 1x2 region, pitch 4
        draw(&shape, &c, &mut dst, 4);
        assert_eq!(dst, [255; 8]);
    }
}
