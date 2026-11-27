pub mod headless;
pub mod udev;
pub mod winit;

use smithay::backend::renderer::gles::GlesRenderer;

pub enum Backend {
    None,
    Winit(winit::WinitData),
    Udev(udev::UdevData),
    Headless(headless::HeadlessData),
}

impl Backend {
    pub fn renderer(&mut self) -> Option<&mut GlesRenderer> {
        match self {
            Backend::Winit(w) => Some(w.backend.renderer()),
            Backend::Udev(u) => u.renderer.as_mut(),
            Backend::Headless(h) => Some(&mut h.renderer),
            Backend::None => None,
        }
    }
}
