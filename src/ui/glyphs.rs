//! Drawing glyphs of font files. On iOS the system does it.

use swash::scale::{Render, ScaleContext, Source, StrikeWith, image::Content};
use swash::zeno::{Angle, Format, Transform, Vector};

use super::text::{Mask, Wanted, settings};

#[derive(Default)]
pub struct Drawer(ScaleContext);

impl Drawer {
    pub fn draw(&mut self, wanted: Wanted) -> Option<Mask> {
        let (f, size) = (wanted.face, wanted.size);
        let mut scaler = self
            .0
            .builder(f.font())
            .size(size)
            .hint(false)
            .variations(settings(f.weight, wanted.points))
            .build();
        let sources = [
            Source::ColorOutline(0),
            Source::ColorBitmap(StrikeWith::BestFit),
            Source::Outline,
        ];
        let slant = || Transform::skew(Angle::from_degrees(14.0), Angle::from_degrees(0.0));
        let image = Render::new(&sources)
            .format(Format::Alpha)
            .offset(Vector::new(wanted.shift, 0.0))
            .embolden(if f.embolden { size / 40.0 } else { 0.0 })
            .transform(f.slant.then(slant))
            .render(&mut scaler, wanted.id)?;
        (image.placement.width > 0).then(|| Mask {
            width: image.placement.width as usize,
            height: image.placement.height as usize,
            left: image.placement.left,
            top: image.placement.top,
            colored: image.content == Content::Color,
            data: image.data,
        })
    }
}
