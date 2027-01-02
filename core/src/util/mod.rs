pub mod chapter;
pub mod fs;
pub mod image;
pub mod lang;

#[cfg(test)]
mod generated_tests;

pub(crate) fn to_f32(value: impl num_traits::ToPrimitive + Copy) -> f32 {
    value.to_f32().unwrap_or(f32::NAN)
}
