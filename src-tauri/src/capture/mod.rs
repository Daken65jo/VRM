pub mod controller;
#[cfg(test)]
mod integration;
use crate::config::Config;
pub(crate) mod encoder;
pub(crate) mod ring;
#[derive(Debug, PartialEq, serde::Serialize)]
pub enum RingBuffer {
    Ram,
    Disk,
}
#[derive(serde::Serialize)]
pub struct Estimate {
    bytes: f64,
    low: f64,
    high: f64,
    mode: RingBuffer,
}
#[tauri::command]
pub fn estimate(config: crate::config::Config) -> Result<Estimate, String> {
    let c = config;
    let minutes = c.minutes();
    if !(0.5..=30.).contains(&minutes) {
        return Err("مدة غير صالحة".into());
    }
    let res = match c.resolution.as_str() {
        "720p" => 0.52,
        "1080p" => 1.,
        "1440p" => 1.62,
        _ => return Err("resolution".into()),
    };
    let fps = match c.fps {
        30 => 0.65,
        60 => 1.,
        _ => return Err("fps".into()),
    };
    let rates = match c.codec.as_str() {
        "H.264" => [13., 20., 30., 46.],
        "HEVC" if c.maxwell => [10., 15.5, 22., 34.],
        "HEVC" => [8.5, 13., 18.5, 29.],
        _ => return Err("codec".into()),
    };
    let base = rates[match c.quality.as_str() {
        "Medium" => 0,
        "High" => 1,
        "Very High" => 2,
        "Ultra" => 3,
        _ => return Err("quality".into()),
    }];
    let bytes = (base * res * fps + 0.480) * 1e6 * minutes * 60. / 8. * 1.015;
    Ok(Estimate {
        bytes,
        low: bytes * 0.82,
        high: bytes * 1.18,
        mode: if minutes <= 5. {
            RingBuffer::Ram
        } else {
            RingBuffer::Disk
        },
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn size() {
        let mut c = crate::config::Config::default();
        c.preset = Some(1);
        let s = estimate(c.clone()).unwrap();
        assert!((s.bytes - 102616500.).abs() < 0.01);
        c.maxwell = true;
        c.resolution = "720p".into();
        c.fps = 30;
        assert!(
            (estimate(c.clone()).unwrap().bytes - (15.5 * 0.52 * 0.65 + 0.48) * 7612500.).abs()
                < 0.01
        );
        c.codec = "H.264".into();
        c.quality = "Very High".into();
        let s = estimate(c.clone()).unwrap();
        assert!((s.high - (30. * 0.52 * 0.65 + 0.48) * 7612500. * 1.18).abs() < 0.01);
        c.quality = "Ultra".into();
        let u_h264 = estimate(c.clone()).unwrap();
        assert!((u_h264.bytes - (46. * 0.52 * 0.65 + 0.48) * 7612500.).abs() < 0.01);
        c.codec = "HEVC".into();
        c.resolution = "1080p".into();
        c.fps = 60;
        c.maxwell = false;
        let u_hevc = estimate(c.clone()).unwrap();
        assert!((u_hevc.bytes - (29. + 0.48) * 7612500.).abs() < 0.01);
        c.maxwell = true;
        let u_max = estimate(c).unwrap();
        assert!((u_max.bytes - (34. + 0.48) * 7612500.).abs() < 0.01);
    }
    #[test]
    fn threshold() {
        for (m, mode) in [(5., RingBuffer::Ram), (5.01, RingBuffer::Disk)] {
            assert_eq!(
                estimate(crate::config::Config {
                    preset: None,
                    custom_minutes: m,
                    ..Default::default()
                })
                .unwrap()
                .mode,
                mode
            )
        }
    }
}
