//! The Detail page's blurred background (Settings → Appearance → Detail
//! background): the title's backdrop shrunk to a thumbnail and blurred until
//! only its colour fields remain, then stretched behind the whole page under
//! a dark scrim (`crates/ui/detail.slint`). Shrinking first keeps the blur
//! cheap (about 9k pixels per pass) and lets Slint's smooth upscale finish
//! the softening, so it costs well under a millisecond on the UI thread.
use super::*;

/// Width of the blurred thumbnail; the height follows the artwork.
const BLUR_WIDTH: usize = 128;

/// A small, heavily blurred copy of `pixels`, or `None` for empty artwork.
pub fn blurred_backdrop(
    pixels: &SharedPixelBuffer<Rgba8Pixel>,
) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let (src_w, src_h) = (pixels.width() as usize, pixels.height() as usize);
    if src_w < 2 || src_h < 2 {
        return None;
    }
    let width = BLUR_WIDTH.min(src_w);
    let height = (src_h * width / src_w).max(2);
    let src = pixels.as_slice();
    // Box-average downscale: each thumbnail pixel averages its source cell,
    // so fine detail (text, grain) cannot alias into bright specks.
    let mut channels = vec![[0u32; 3]; width * height];
    for (ty, row) in channels.chunks_mut(width).enumerate() {
        let (y0, y1) = (
            ty * src_h / height,
            ((ty + 1) * src_h / height).max(ty * src_h / height + 1),
        );
        for (tx, out) in row.iter_mut().enumerate() {
            let (x0, x1) = (
                tx * src_w / width,
                ((tx + 1) * src_w / width).max(tx * src_w / width + 1),
            );
            // Sample at most a 4x4 grid per cell: large backdrops stay cheap
            // and the blur below hides the difference.
            let (sy, sx) = (((y1 - y0) / 4).max(1), ((x1 - x0) / 4).max(1));
            let (mut sum, mut count) = ([0u32; 3], 0u32);
            for y in (y0..y1.min(src_h)).step_by(sy) {
                for x in (x0..x1.min(src_w)).step_by(sx) {
                    let p = src[y * src_w + x];
                    sum[0] += p.r as u32;
                    sum[1] += p.g as u32;
                    sum[2] += p.b as u32;
                    count += 1;
                }
            }
            let count = count.max(1);
            *out = [sum[0] / count, sum[1] / count, sum[2] / count];
        }
    }
    blur(&mut channels, width, height);
    cap_brightness(&mut channels);
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(width as u32, height as u32);
    for (out, [r, g, b]) in buffer.make_mut_slice().iter_mut().zip(channels) {
        *out = Rgba8Pixel {
            r: r as u8,
            g: g as u8,
            b: b as u8,
            a: 255,
        };
    }
    Some(buffer)
}

/// Bright artwork (sky, snow, white sets) would leave white text under 4.5:1
/// even under the scrim, so values above a knee are compressed: hue and
/// saturation stay, only the brightness is capped (255 maps to 128).
fn cap_brightness(pixels: &mut [[u32; 3]]) {
    const KNEE: u32 = 80;
    const TOP: u32 = 128;
    for p in pixels {
        let v = p[0].max(p[1]).max(p[2]);
        if v <= KNEE {
            continue;
        }
        let capped = KNEE + (v - KNEE) * (TOP - KNEE) / (255 - KNEE);
        for c in p.iter_mut() {
            *c = *c * capped / v;
        }
    }
}

/// Three box passes each way approximate a wide Gaussian; the radius scales
/// with the thumbnail, as in Nuvio's cinematic background.
fn blur(pixels: &mut [[u32; 3]], width: usize, height: usize) {
    let radius = (width.min(height) / 12).max(2);
    let mut scratch = vec![[0u32; 3]; pixels.len()];
    for _ in 0..3 {
        box_pass(pixels, &mut scratch, width, height, radius, true);
        box_pass(&scratch, pixels, width, height, radius, false);
    }
}

fn box_pass(
    source: &[[u32; 3]],
    target: &mut [[u32; 3]],
    width: usize,
    height: usize,
    radius: usize,
    horizontal: bool,
) {
    let (length, lines, stride) = if horizontal {
        (width, height, 1)
    } else {
        (height, width, width)
    };
    let count = (radius * 2 + 1) as u32;
    let r = radius as isize;
    for line in 0..lines {
        let start = if horizontal { line * width } else { line };
        let at = |i: isize| source[start + (i.clamp(0, length as isize - 1) as usize) * stride];
        let mut sum = [0u32; 3];
        for offset in -r..=r {
            let p = at(offset);
            for c in 0..3 {
                sum[c] += p[c];
            }
        }
        for position in 0..length as isize {
            target[start + position as usize * stride] =
                [sum[0] / count, sum[1] / count, sum[2] / count];
            let (leaving, entering) = (at(position - r), at(position + r + 1));
            for c in 0..3 {
                sum[c] = sum[c] + entering[c] - leaving[c];
            }
        }
    }
}

/// The hero art for the blurred page: its lower part shaded for the hero
/// text, about as strongly as the canvas scrim it replaces (to 28% at 70% of
/// the height, smoothstepped from 25%), then faded out (smootherstep from
/// 58%), so it melts into the blurred background the way Nuvio feathers its
/// hero while the title, metadata and synopsis keep 4.5:1.
pub fn feathered_backdrop(pixels: &SharedPixelBuffer<Rgba8Pixel>) -> SharedPixelBuffer<Rgba8Pixel> {
    let mut out = pixels.clone();
    let (width, height) = (out.width() as usize, out.height() as usize);
    let span = |y: usize, from: f32, to: f32| -> f32 {
        ((y as f32 / height.max(1) as f32 - from) / (to - from)).clamp(0.0, 1.0)
    };
    let shade_from = height / 4;
    for (y, row) in out
        .make_mut_slice()
        .chunks_mut(width.max(1))
        .enumerate()
        .skip(shade_from)
    {
        let s = span(y, 0.25, 0.70);
        let keep = 1.0 - 0.72 * s * s * (3.0 - 2.0 * s);
        let t = span(y, 0.58, 1.0);
        let alpha = 1.0 - t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
        let a = (alpha * 255.0).round() as u8;
        for p in row {
            p.r = (p.r as f32 * keep) as u8;
            p.g = (p.g as f32 * keep) as u8;
            p.b = (p.b as f32 * keep) as u8;
            p.a = a;
        }
    }
    out
}

/// The blurred background is on and Reduce effects is off (the page hides it
/// then, see `detail.slint`).
fn feather_wanted(app: &AppWindow) -> bool {
    (**app)
        .global::<nova_ui_shared::DetailContent>()
        .get_background_blurred()
        && !(**app).global::<nova_ui::Effects>().get_reduced()
}

impl Bridge {
    /// Set the Detail backdrop and the blurred page background made from it.
    /// Make or drop the feathered copy when the blur setting or Reduce
    /// effects changes with a title open, so it exists exactly while the
    /// blurred background can show.
    pub(super) fn sync_feathered_backdrop(app: &AppWindow) {
        let content = (**app).global::<nova_ui_shared::DetailContent>();
        if !feather_wanted(app) {
            content.set_backdrop_feathered(Image::default());
        } else if content.get_backdrop_feathered().size().width == 0
            && let Some(pixels) = app.get_selected_backdrop().to_rgba8()
        {
            content.set_backdrop_feathered(Image::from_rgba8(feathered_backdrop(&pixels)));
        }
    }

    pub(super) fn publish_detail_backdrop(
        app: &AppWindow,
        pixels: Option<SharedPixelBuffer<Rgba8Pixel>>,
    ) {
        let content = (**app).global::<nova_ui_shared::DetailContent>();
        match pixels {
            Some(pixels) => {
                let blurred = blurred_backdrop(&pixels)
                    .map(Image::from_rgba8)
                    .unwrap_or_default();
                content.set_backdrop_blur(blurred);
                // The feathered copy costs a second full-size image, so it is
                // made only while the blurred background can show.
                content.set_backdrop_feathered(if feather_wanted(app) {
                    Image::from_rgba8(feathered_backdrop(&pixels))
                } else {
                    Image::default()
                });
                app.set_selected_backdrop(Image::from_rgba8(pixels));
            }
            None => {
                content.set_backdrop_blur(Image::default());
                content.set_backdrop_feathered(Image::default());
                app.set_selected_backdrop(Image::default());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blur_shrinks_and_softens_a_hard_edge() {
        // White left half, black right half.
        let mut art = SharedPixelBuffer::<Rgba8Pixel>::new(640, 360);
        for (i, p) in art.make_mut_slice().iter_mut().enumerate() {
            let v = if i % 640 < 320 { 255 } else { 0 };
            *p = Rgba8Pixel {
                r: v,
                g: v,
                b: v,
                a: 255,
            };
        }
        let blurred = blurred_backdrop(&art).unwrap();
        assert_eq!((blurred.width(), blurred.height()), (128, 72));
        let row = &blurred.as_slice()[36 * 128..37 * 128];
        // Far edges keep their tone (white capped for text contrast); the
        // seam becomes a wide ramp.
        assert!((120..=128).contains(&row[0].r) && row[127].r < 15);
        let ramp = row.iter().filter(|p| (20..115).contains(&p.r)).count();
        assert!(ramp >= 12, "ramp {ramp}");
        assert!(blurred_backdrop(&SharedPixelBuffer::new(1, 1)).is_none());
    }
}
