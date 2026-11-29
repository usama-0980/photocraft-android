//! Pure conversion from Android `MotionEvent` stylus axes (`AMOTION_EVENT_AXIS_PRESSURE`,
//! `AMOTION_EVENT_AXIS_TILT`, `AMOTION_EVENT_AXIS_ORIENTATION`) to [`crate::Sample`].

use crate::Sample;

/// Converts Android `(pressure, tilt_rad, orientation_rad, eraser)` into a sanitized [`Sample`].
///
/// Android reports `tilt_rad` as the angle from vertical (`0..=PI/2`) and `orientation_rad` as the
/// clockwise angle from up (`-PI..=PI`: `+PI/2` points right, `+-PI` points toward the user).
/// W3C Pointer Events (`tilt_x`, `tilt_y`) use degrees in `-90..=90` with `+x` right and `+y`
/// toward the user.
pub fn sample_from_motion(pressure: f32, tilt_rad: f32, orientation_rad: f32, eraser: bool) -> Sample {
    let (tilt_x, tilt_y) = if tilt_rad.is_finite() && orientation_rad.is_finite() && tilt_rad > 0.0 {
        let sin_t = tilt_rad.sin();
        let cos_t = tilt_rad.cos();
        let tx = (sin_t * orientation_rad.sin()).atan2(cos_t).to_degrees();
        let ty = (sin_t * (-orientation_rad.cos())).atan2(cos_t).to_degrees();
        (tx, ty)
    } else {
        (0.0, 0.0)
    };
    Sample {
        pressure,
        tilt_x,
        tilt_y,
        rotation: 0.0,
        eraser,
    }
    .sanitized()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::FRAC_PI_4;
    use std::f32::consts::FRAC_PI_2;
    use std::f32::consts::PI;

    #[test]
    fn converts_tilt_and_orientation_to_w3c_degrees() {
        let right = sample_from_motion(0.6, FRAC_PI_4, FRAC_PI_2, false);
        assert!((right.pressure - 0.6).abs() < 1e-5);
        assert!((right.tilt_x - 45.0).abs() < 0.05, "got {}", right.tilt_x);
        assert!(right.tilt_y.abs() < 0.05, "got {}", right.tilt_y);
        assert!(!right.eraser);

        let toward_user = sample_from_motion(0.8, FRAC_PI_4, PI, true);
        assert!(toward_user.tilt_x.abs() < 0.05);
        assert!((toward_user.tilt_y - 45.0).abs() < 0.05);
        assert!(toward_user.eraser);

        let upright = sample_from_motion(0.5, 0.0, 1.23, false);
        assert_eq!((upright.tilt_x, upright.tilt_y), (0.0, 0.0));
    }
}
