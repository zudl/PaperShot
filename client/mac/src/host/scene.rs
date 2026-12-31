use std::sync::Arc;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::CGImage;
use objc2_quartz_core::{CALayer, CATransaction, kCAFilterNearest};
use papershot_core::canvas::{Canvas, Image};
use papershot_core::geometry::{PixelRect, Rect, Transform};
use papershot_core::surface::{Plate, Plates};

use super::to_points;
use crate::canvas::{CgCanvas, cg_color, cg_image, render};

/// `Plates` as layers: they need no memory of the size of the window.
#[derive(Default)]
pub struct Scene {
    flat: Vec<Retained<CALayer>>,
    painted: Option<Retained<CALayer>>,
    /// Of the first layer.
    image: Option<Image>,
}

impl Scene {
    /// `paint` paints what is over the flat ones.
    pub fn show(
        &mut self,
        on: &CALayer,
        scale: f64,
        plates: &Plates,
        paint: impl FnOnce(&mut CgCanvas),
    ) {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        while self.flat.len() < plates.flat.len() {
            self.flat.push(added(on));
        }
        for layer in &self.flat[plates.flat.len()..] {
            layer.setHidden(true);
        }
        for (index, plate) in plates.flat.iter().enumerate() {
            let layer = self.flat[index].clone();
            layer.setHidden(false);
            layer.setBorderWidth(0.0);
            layer.setBackgroundColor(None);
            match plate {
                Plate::Image(image) => {
                    layer.setFrame(to_points(image.size.into(), scale));
                    self.show_image(&layer, image);
                }
                Plate::Fill(rect, color) => {
                    layer.setFrame(to_points(*rect, scale));
                    layer.setBackgroundColor(Some(&cg_color(*color)));
                }
                Plate::Border(rect, width, color) => {
                    layer.setFrame(to_points(*rect, scale));
                    layer.setBorderWidth(width / scale);
                    layer.setBorderColor(Some(&cg_color(*color)));
                    // As the round joins of a stroke.
                    layer.setCornerRadius(width / 2.0 / scale);
                }
            }
        }
        self.show_painted(on, scale, plates.painted, paint);
        CATransaction::commit();
    }

    fn show_image(&mut self, layer: &CALayer, image: &Image) {
        let shown = self.image.as_ref();
        if shown.is_some_and(|shown| Arc::ptr_eq(&shown.pixels, &image.pixels)) {
            return;
        }
        layer.setOpaque(true);
        layer.setMagnificationFilter(unsafe { kCAFilterNearest });
        set_picture(layer, cg_image(image));
        self.image = Some(image.clone());
    }

    fn show_painted(
        &mut self,
        on: &CALayer,
        scale: f64,
        area: Option<Rect>,
        paint: impl FnOnce(&mut CgCanvas),
    ) {
        let Some(area) = area.map(PixelRect::covering) else {
            if let Some(layer) = self.painted.take() {
                layer.removeFromSuperlayer();
            }
            return;
        };
        let place = Rect::from(area);
        let picture = render(area.size(), |canvas| {
            canvas.transform(Transform {
                scale_x: 1.0,
                scale_y: 1.0,
                dx: -place.x,
                dy: -place.y,
            });
            paint(canvas);
        });
        let layer = self.painted.get_or_insert_with(|| added(on));
        layer.setZPosition(1.0);
        layer.setFrame(to_points(place, scale));
        set_picture(layer, picture);
    }
}

impl Drop for Scene {
    fn drop(&mut self) {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        for layer in self.flat.iter().chain(&self.painted) {
            layer.removeFromSuperlayer();
        }
        CATransaction::commit();
    }
}

fn added(on: &CALayer) -> Retained<CALayer> {
    let layer = CALayer::new();
    on.addSublayer(&layer);
    layer
}

fn set_picture(layer: &CALayer, picture: Option<CFRetained<CGImage>>) {
    let picture = picture.as_deref().map(|picture| {
        let object: &AnyObject = picture.as_ref();
        object
    });
    unsafe { layer.setContents(picture) };
}
