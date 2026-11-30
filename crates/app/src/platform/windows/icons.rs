use slint::Image;

/// None: every app gets the shipped icon until #115 takes each one's from its program.
pub fn find(_icon: &str, _px: u32, _scale: f32) -> Option<Image> {
    None
}
