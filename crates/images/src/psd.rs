//! Photoshop's merged composite, decoded by the shared PSD implementation and colour managed by
//! DesignCraft for its active display profile. Spot channels print over the composite in their
//! ink colours, so a file separated into spot inks (with empty process plates) shows its image.

use craft_psd::header::ColorMode;

use designcraft_color::Color;
use designcraft_color::cms::Lab;
use designcraft_color::cms::lab::lab_to_srgb;

use crate::CmykRaster;
use crate::colour::{DisplayColour, Pixels, to_display_rgba};

/// The largest decoded raster in RGBA bytes.
const MAX_RGBA_BYTES: u64 = 512 << 20;

pub(crate) fn decode(bytes: &[u8]) -> Option<image::RgbaImage> {
    let (file, _) = craft_psd::PsdFile::from_bytes_salvaging(bytes).ok()?;
    let header = &file.header;
    let pixels = usize::try_from(header.width).ok()?.checked_mul(usize::try_from(header.height).ok()?)?;
    if u64::try_from(pixels).ok()?.checked_mul(4)? > MAX_RGBA_BYTES {
        return None;
    }
    let spots = spot_inks(&file);
    if header.color_mode == ColorMode::Cmyk {
        let decoded = file.decode_merged().ok()?;
        let raster = cmyk(&file, &decoded, pixels)?;
        let rgba = to_display_rgba(Pixels::Cmyk(raster), file.icc_profile(), &DisplayColour::active())?;
        return Some(overprint(rgba, &file, &decoded, &spots));
    }
    let composite = file.composite_rgba8().ok()?;
    let rgba = image::RgbaImage::from_raw(composite.width, composite.height, composite.data)?;
    let rgba = match (header.color_mode, file.icc_profile()) {
        (ColorMode::Grayscale | ColorMode::Duotone, Some(icc)) => to_display_rgba(Pixels::Gray(rgba), Some(icc), &DisplayColour::active())?,
        (ColorMode::Rgb, Some(icc)) => to_display_rgba(Pixels::Rgb(rgba), Some(icc), &DisplayColour::active())?,
        _ => rgba,
    };
    if spots.is_empty() || !matches!(header.color_mode, ColorMode::Rgb | ColorMode::Grayscale) {
        return Some(rgba);
    }
    let decoded = file.decode_merged().ok()?;
    Some(overprint(rgba, &file, &decoded, &spots))
}

/// A spot channel of the merged image and the display colour of its ink.
struct SpotInk {
    channel: usize,
    rgb: [f32; 3],
}

/// The spot channels named by the channel display info (resource 1077, else 1007). Its records
/// list the extra channels in order and end with the last channel; a merged transparency the
/// records leave out comes before them.
fn spot_inks(file: &craft_psd::PsdFile) -> Vec<SpotInk> {
    use craft_psd::channel_resources::display_info;
    let Some(colour) = file.header.color_mode.color_channels() else {
        return Vec::new();
    };
    let records: Vec<_> = match (file.resource(1077), file.resource(1007)) {
        (Some(r), _) => display_info(&r.data, true).collect(),
        (None, Some(r)) => display_info(&r.data, false).collect(),
        (None, None) => return Vec::new(),
    };
    let channels = usize::from(file.header.channels);
    let first_extra = usize::from(colour) + usize::from(file.merged_has_alpha());
    let Some(first) = channels.checked_sub(records.len()).filter(|&first| first >= usize::from(colour)) else {
        return Vec::new();
    };
    records
        .iter()
        .enumerate()
        .filter(|(_, record)| record.kind == 2)
        .map(|(i, record)| (first + i, record))
        .filter(|&(channel, _)| channel >= first_extra)
        .filter_map(|(channel, record)| {
            let rgb = ink_colour(record.space, record.components);
            if rgb.is_none() {
                log::warn!("PSD spot channel {channel}: colour space {} is not supported; channel not shown", record.space);
            }
            Some(SpotInk { channel, rgb: rgb? })
        })
        .collect()
}

/// Display sRGB of a Photoshop colour record (RGB, HSB, CMYK, Lab or grey).
fn ink_colour(space: u16, c: [u16; 4]) -> Option<[f32; 3]> {
    let unit = |v: u16| f32::from(v) / 65_535.0;
    let signed = |v: u16| f32::from(i16::from_be_bytes(v.to_be_bytes())) / 100.0;
    let rgb = match space {
        0 => [unit(c[0]), unit(c[1]), unit(c[2])],
        1 => hsb_to_rgb(unit(c[0]), unit(c[1]), unit(c[2])),
        // Photoshop stores 0 for full ink.
        2 => Color::cmyk(1.0 - unit(c[0]), 1.0 - unit(c[1]), 1.0 - unit(c[2]), 1.0 - unit(c[3])).to_rgb(),
        7 => lab_to_srgb(Lab { l: f32::from(c[0]) / 100.0, a: signed(c[1]), b: signed(c[2]) }),
        8 => [1.0 - f32::from(c[0].min(10_000)) / 10_000.0; 3],
        _ => return None,
    };
    rgb.iter().all(|v| v.is_finite()).then(|| rgb.map(|v| v.clamp(0.0, 1.0)))
}

fn hsb_to_rgb(h: f32, s: f32, v: f32) -> [f32; 3] {
    let h = (h * 6.0).rem_euclid(6.0);
    let f = h.fract();
    let (p, q, t) = (v * (1.0 - s), v * (1.0 - s * f), v * (1.0 - s * (1.0 - f)));
    match h as u8 {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
}

/// Print each spot ink over `rgba`, in channel order. Inks overprint: each one darkens what is
/// under it towards its colour by its coverage, like ink on paper. Photoshop's channel solidity is
/// a screen preview setting and is not applied, as when such files are placed for print.
fn overprint(mut rgba: image::RgbaImage, file: &craft_psd::PsdFile, decoded: &[u8], spots: &[SpotInk]) -> image::RgbaImage {
    let header = &file.header;
    let Some(plane) = usize::try_from(header.height).ok().and_then(|h| header.row_bytes().checked_mul(h)) else {
        return rgba;
    };
    let depth = usize::from(header.depth / 8);
    if !matches!(header.depth, 8 | 16) {
        return rgba;
    }
    for spot in spots {
        let Some(samples) = spot.channel.checked_mul(plane).and_then(|at| decoded.get(at..at.checked_add(plane)?)) else {
            log::warn!("PSD spot channel {} has no pixel data; channel not shown", spot.channel);
            continue;
        };
        // Per 8-bit coverage, the factor each display channel is multiplied by.
        let table: Vec<[u8; 3]> = (0..=255u16)
            .map(|ink| {
                let t = f32::from(ink) / 255.0;
                spot.rgb.map(|c| ((1.0 - t * (1.0 - c)) * 255.0).round() as u8)
            })
            .collect();
        for (pixel, sample) in rgba.pixels_mut().zip(samples.chunks_exact(depth)) {
            // Stored inverted: 255 is no ink.
            let ink = 255 - sample[0];
            if ink == 0 {
                continue;
            }
            let factor = table[usize::from(ink)];
            for (value, f) in pixel.0[..3].iter_mut().zip(factor) {
                *value = ((u16::from(*value) * u16::from(f) + 127) / 255) as u8;
            }
        }
    }
    rgba
}

fn cmyk(file: &craft_psd::PsdFile, decoded: &[u8], pixels: usize) -> Option<CmykRaster> {
    let header = &file.header;
    if !matches!(header.depth, 8 | 16) || header.channels < 4 {
        return None;
    }
    let plane = header.row_bytes().checked_mul(usize::try_from(header.height).ok()?)?;
    let needed = plane.checked_mul(4)?;
    if decoded.len() < needed {
        return None;
    }
    let alpha_plane = if file.merged_has_alpha() { Some(decoded.get(needed..needed.checked_add(plane)?)?) } else { None };
    let sample = |channel: usize, pixel: usize| -> Option<u8> {
        let bytes_per_sample = usize::from(header.depth / 8);
        let at = channel.checked_mul(plane)?.checked_add(pixel.checked_mul(bytes_per_sample)?)?;
        let value = match header.depth {
            8 => *decoded.get(at)?,
            16 => {
                let v = u16::from_be_bytes(decoded.get(at..at.checked_add(2)?)?.try_into().ok()?);
                ((u32::from(v) * 255 + 32_767) / 65_535) as u8
            }
            _ => return None,
        };
        Some(255 - value)
    };
    let mut inks = Vec::new();
    inks.try_reserve_exact(pixels.checked_mul(4)?).ok()?;
    let mut alpha = Vec::new();
    if alpha_plane.is_some() {
        alpha.try_reserve_exact(pixels).ok()?;
    }
    for p in 0..pixels {
        for channel in 0..4 {
            inks.push(sample(channel, p)?);
        }
        if let Some(plane) = alpha_plane {
            let bytes_per_sample = usize::from(header.depth / 8);
            let at = p.checked_mul(bytes_per_sample)?;
            let a = match header.depth {
                8 => *plane.get(at)?,
                16 => {
                    let v = u16::from_be_bytes(plane.get(at..at.checked_add(2)?)?.try_into().ok()?);
                    ((u32::from(v) * 255 + 32_767) / 65_535) as u8
                }
                _ => return None,
            };
            alpha.push(a);
        }
    }
    let alpha = alpha.iter().any(|&a| a < 255).then_some(alpha);
    Some(CmykRaster { width: header.width, height: header.height, cmyk: inks, alpha })
}

/// ResolutionInfo stores pixels per inch regardless of its display units. Read only the
/// borrowed head within the declared resource section, without allocating or decoding pixels.
/// Preserve the placement policy from #2550: reject incomplete or out-of-range values.
pub(crate) fn resolution(bytes: &[u8]) -> Option<(f64, f64)> {
    let head = craft_psd::HeadView::from_bytes(bytes).ok()?;
    for resource in head.resources() {
        let resource = resource.ok()?;
        if resource.id == craft_psd::resources::ids::RESOLUTION_INFO {
            let info = craft_psd::ResolutionInfo::from_bytes(resource.data).ok()?;
            let (h, v) = (info.h_res(), info.v_res());
            return ((1.0..=10_000.0).contains(&h) && (1.0..=10_000.0).contains(&v)).then_some((h, v));
        }
    }
    None
}
