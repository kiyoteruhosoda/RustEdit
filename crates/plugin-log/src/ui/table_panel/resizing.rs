pub trait ResizePolicy {
    #[expect(clippy::too_many_arguments, reason = "legacy")]
    fn resize_width(&self, current: f32, delta_x: f32, min: f32, max: f32, handle: f32) -> f32;
}

pub struct ClampResizePolicy;

impl ResizePolicy for ClampResizePolicy {
    fn resize_width(&self, current: f32, delta_x: f32, min: f32, max: f32, handle: f32) -> f32 {
        (current + delta_x).clamp(min + handle, max)
    }
}
