//! A small Enhanced Metafile writer. Quick Look and older viewers leave a
//! native chart out of a document but do draw a metafile, text included.
//!
//! Coordinates are twentieths of a point from the top left corner.

use super::ooxml::{EAST_ASIA_FONT, LATIN_FONT, advance, scripts};

/// Record types of [MS-EMF].
mod record {
    pub(super) const HEADER: u32 = 1;
    pub(super) const SET_WINDOW_EXTENT: u32 = 9;
    pub(super) const SET_WINDOW_ORIGIN: u32 = 10;
    pub(super) const SET_VIEWPORT_EXTENT: u32 = 11;
    pub(super) const SET_VIEWPORT_ORIGIN: u32 = 12;
    pub(super) const END: u32 = 14;
    pub(super) const SET_MAP_MODE: u32 = 17;
    pub(super) const SET_BACKGROUND_MODE: u32 = 18;
    pub(super) const SET_TEXT_ALIGN: u32 = 22;
    pub(super) const SET_TEXT_COLOR: u32 = 24;
    pub(super) const SELECT_OBJECT: u32 = 37;
    pub(super) const CREATE_PEN: u32 = 38;
    pub(super) const CREATE_BRUSH: u32 = 39;
    pub(super) const DELETE_OBJECT: u32 = 40;
    pub(super) const ELLIPSE: u32 = 42;
    pub(super) const RECTANGLE: u32 = 43;
    pub(super) const CREATE_FONT: u32 = 82;
    pub(super) const TEXT: u32 = 84;
    pub(super) const POLYGON: u32 = 86;
    pub(super) const POLYLINE: u32 = 87;
}

/// Stock objects, selected before the ones in use are deleted.
const NO_BRUSH: u32 = 0x8000_0005;
const NO_PEN: u32 = 0x8000_0008;
const SYSTEM_FONT: u32 = 0x8000_000D;
/// Every object is deleted right after use, so one handle serves them all.
const HANDLE: u32 = 1;

pub(super) type Point = (f64, f64);

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Align {
    Left,
    Center,
    Right,
}

pub(super) struct Emf {
    width: i32,
    height: i32,
    records: Vec<u8>,
    count: u32,
}

fn round(value: f64) -> i32 {
    value.round() as i32
}

/// "RRGGBB" as the metafile's 0x00BBGGRR.
fn color(hex: &str) -> u32 {
    u32::from_str_radix(hex, 16)
        .unwrap_or_default()
        .swap_bytes()
        >> 8
}

/// The width of `text` in points as `Emf::text` sets it.
pub(super) fn text_width(text: &str, size: f64) -> f64 {
    text.chars().map(advance).sum::<f64>() * size
}

impl Emf {
    pub(super) fn new(width: f64, height: f64) -> Self {
        let mut emf = Self {
            width: round(width),
            height: round(height),
            records: Vec::new(),
            count: 1,
        };
        let extent = [emf.width, emf.height];
        const ANISOTROPIC: i32 = 8;
        const TRANSPARENT: i32 = 1;
        emf.record(record::SET_MAP_MODE, &[ANISOTROPIC]);
        emf.record(record::SET_WINDOW_ORIGIN, &[0, 0]);
        emf.record(record::SET_WINDOW_EXTENT, &extent);
        emf.record(record::SET_VIEWPORT_ORIGIN, &[0, 0]);
        emf.record(record::SET_VIEWPORT_EXTENT, &extent);
        emf.record(record::SET_BACKGROUND_MODE, &[TRANSPARENT]);
        emf
    }

    fn raw(&mut self, kind: u32, body: &[u8]) {
        let padding = body.len().next_multiple_of(4) - body.len();
        let size = (8 + body.len() + padding) as u32;
        self.records.extend(kind.to_le_bytes());
        self.records.extend(size.to_le_bytes());
        self.records.extend(body);
        self.records.extend(std::iter::repeat_n(0, padding));
        self.count += 1;
    }

    fn record(&mut self, kind: u32, values: &[i32]) {
        let body: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.raw(kind, &body);
    }

    fn command(&mut self, kind: u32, value: u32) {
        self.raw(kind, &value.to_le_bytes());
    }

    /// Runs `draw` with only a brush of the given color.
    fn filled(&mut self, fill: &str, draw: impl FnOnce(&mut Self)) {
        self.record(
            record::CREATE_BRUSH,
            &[HANDLE as i32, 0, color(fill) as i32, 0],
        );
        self.command(record::SELECT_OBJECT, HANDLE);
        self.command(record::SELECT_OBJECT, NO_PEN);
        draw(self);
        self.command(record::SELECT_OBJECT, NO_BRUSH);
        self.command(record::DELETE_OBJECT, HANDLE);
    }

    pub(super) fn rect(&mut self, x: f64, y: f64, width: f64, height: f64, fill: &str) {
        self.filled(fill, |emf| {
            let corners = [x, y, x + width, y + height].map(round);
            emf.record(record::RECTANGLE, &corners);
        });
    }

    pub(super) fn dot(&mut self, (x, y): Point, radius: f64, fill: &str) {
        self.filled(fill, |emf| {
            let corners = [x - radius, y - radius, x + radius, y + radius].map(round);
            emf.record(record::ELLIPSE, &corners);
        });
    }

    fn points(&mut self, kind: u32, points: &[Point]) {
        let bound = |pick: fn(&Point) -> f64, choose: fn(f64, f64) -> f64| {
            round(points.iter().map(pick).reduce(choose).unwrap_or_default())
        };
        let mut body = Vec::new();
        for value in [
            bound(|p| p.0, f64::min),
            bound(|p| p.1, f64::min),
            bound(|p| p.0, f64::max),
            bound(|p| p.1, f64::max),
            points.len() as i32,
        ] {
            body.extend(value.to_le_bytes());
        }
        for (x, y) in points {
            body.extend((round(*x) as i16).to_le_bytes());
            body.extend((round(*y) as i16).to_le_bytes());
        }
        self.raw(kind, &body);
    }

    pub(super) fn polygon(&mut self, points: &[Point], fill: &str) {
        self.filled(fill, |emf| emf.points(record::POLYGON, points));
    }

    pub(super) fn line(&mut self, points: &[Point], weight: f64, stroke: &str) {
        let pen = [HANDLE as i32, 0, round(weight), 0, color(stroke) as i32];
        self.record(record::CREATE_PEN, &pen);
        self.command(record::SELECT_OBJECT, HANDLE);
        self.points(record::POLYLINE, points);
        self.command(record::SELECT_OBJECT, NO_PEN);
        self.command(record::DELETE_OBJECT, HANDLE);
    }

    /// One line of text of `size` points with its baseline at `y`.
    pub(super) fn text(
        &mut self,
        (x, y): Point,
        align: Align,
        size: f64,
        bold: bool,
        fill: &str,
        text: &str,
    ) {
        const BASELINE: u32 = 24;
        let em = size * 20.0;
        let width = text_width(text, em);
        let mut x = match align {
            Align::Left => x,
            Align::Center => x - width / 2.0,
            Align::Right => x - width,
        };
        self.command(record::SET_TEXT_ALIGN, BASELINE);
        self.command(record::SET_TEXT_COLOR, color(fill));
        for (chinese, stretch) in scripts(text) {
            let face = if chinese { EAST_ASIA_FONT } else { LATIN_FONT };
            self.font(face, em, bold);
            self.stretch((x, y), em, &stretch);
            self.command(record::SELECT_OBJECT, SYSTEM_FONT);
            self.command(record::DELETE_OBJECT, HANDLE);
            x += text_width(&stretch, em);
        }
    }

    fn font(&mut self, face: &str, em: f64, bold: bool) {
        const SIZE: usize = 324;
        const DEFAULT_CHARSET: u8 = 1;
        let mut body = Vec::with_capacity(SIZE);
        let weight = if bold { 700 } else { 400 };
        for value in [HANDLE as i32, -round(em), 0, 0, 0, weight] {
            body.extend(value.to_le_bytes());
        }
        body.extend([0, 0, 0, DEFAULT_CHARSET, 0, 0, 0, 0]);
        body.extend(face.encode_utf16().take(31).flat_map(u16::to_le_bytes));
        body.resize(SIZE, 0);
        self.raw(record::CREATE_FONT, &body);
        self.command(record::SELECT_OBJECT, HANDLE);
    }

    fn stretch(&mut self, (x, y): Point, em: f64, text: &str) {
        /// Where the string starts, counted from the start of the record.
        const STRING: usize = 76;
        const COMPATIBLE: i32 = 1;
        let units: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let string = units.len().next_multiple_of(4);
        let mut body = Vec::new();
        for value in [0, 0, -1, -1, COMPATIBLE] {
            body.extend(value.to_le_bytes());
        }
        body.extend(1f32.to_le_bytes());
        body.extend(1f32.to_le_bytes());
        for value in [
            round(x),
            round(y),
            (units.len() / 2) as i32,
            STRING as i32,
            0,
            0,
            0,
            -1,
            -1,
            (STRING + string) as i32,
        ] {
            body.extend(value.to_le_bytes());
        }
        body.extend(&units);
        body.resize(body.len() + string - units.len(), 0);
        for c in text.chars() {
            body.extend(round(advance(c) * em).to_le_bytes());
            // The second half of a surrogate pair takes no room.
            body.extend(std::iter::repeat_n(0, 4 * (c.len_utf16() - 1)));
        }
        self.raw(record::TEXT, &body);
    }

    pub(super) fn finish(mut self) -> Vec<u8> {
        const HEADER_SIZE: u32 = 108;
        self.record(record::END, &[0, 16, 20]);
        let size = HEADER_SIZE + self.records.len() as u32;
        // The frame is given in 1/100 mm, on a device of 1440 units per inch.
        let frame = |units: i32| round(f64::from(units) / 1440.0 * 2540.0);
        let (width, height) = (self.width, self.height);
        let mut out = Vec::with_capacity(size as usize);
        out.extend(record::HEADER.to_le_bytes());
        out.extend(HEADER_SIZE.to_le_bytes());
        for value in [0, 0, width, height, 0, 0, frame(width), frame(height)] {
            out.extend(value.to_le_bytes());
        }
        out.extend(b" EMF");
        for value in [0x10000, size, self.count] {
            out.extend(value.to_le_bytes());
        }
        out.extend((HANDLE as u16 + 1).to_le_bytes());
        out.extend(0u16.to_le_bytes());
        for value in [
            0, 0, 0, // no description, no palette
            14_400, 14_400, 254, 254, // the device in units and millimetres
            0, 0, 0, // no pixel format, no OpenGL
            254_000, 254_000, // the device in micrometres
        ] {
            out.extend(i32::to_le_bytes(value));
        }
        out.extend(self.records);
        out
    }
}
