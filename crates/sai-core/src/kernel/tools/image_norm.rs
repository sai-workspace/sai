//! 【内置内核】【多模态图片安全规范化】为发往各 LLM 视觉接口的图片执行分辨率、像素量与体积收敛，
//! 防止超长移动端全页截图（如 1170×9990）触发上游 400 `invalid_request_error` 并污染整条会话历史。
//!
//! 解码层保持 UI 无关：
//! - 宿主（如 Winc）可通过 [`set_raster_decoder`] 注入轻量栅格解码器；
//! - 启用 `image-decode` 特性时（如 `sai-tui`）自动使用 `image` crate 支持 PNG/JPEG/GIF/WebP/BMP；
//! - 无任何可选依赖时仍内置纯 Rust `png` 解码兜底。

use std::io::Cursor;
use std::sync::OnceLock;

/// 发往上游模型接口的单边最大像素上限（兼容 Anthropic 多图 2000px、OpenAI 2048px 与 DeepSeek 4096px 限制）。
pub const MAX_LLM_IMAGE_EDGE: u32 = 2000;
/// 发往上游模型接口的单张最大像素总量（约 2.4 MP，兼顾清晰度与 Token/网关安全）。
pub const MAX_LLM_IMAGE_PIXELS: u64 = 2_400_000;
/// 编码后单张图片的目标体积上限（1.5 MiB 原始字节，对应约 2.0 MiB Base64）。
pub const MAX_LLM_IMAGE_BYTES: usize = 1_500_000;

/// 通用已解码 RGBA8888 栅格图像载荷。
#[derive(Debug, Clone)]
pub struct DecodedRaster {
    /// 图像宽度（像素）。
    pub width: u32,
    /// 图像高度（像素）。
    pub height: u32,
    /// 按行主序存储的 RGBA8888 像素字节（长度应为 `width * height * 4`）。
    pub rgba: Vec<u8>,
    /// 是否存在半透明/透明像素（无透明时重编码自动剔除 Alpha 通道缩小体积）。
    pub transparent: bool,
}

/// 宿主可注入的栅格图片解码回调签名。
pub type RasterDecoderFn = fn(&[u8]) -> Option<DecodedRaster>;

static CUSTOM_DECODER: OnceLock<RasterDecoderFn> = OnceLock::new();

/// 注册宿主提供的栅格图片解码器（如 Winc 的 `winc-preview`），仅首次调用生效。
///
/// 参数:
/// - `decoder`: 将原始图片字节解码为 [`DecodedRaster`] 的函数指针
pub fn set_raster_decoder(decoder: RasterDecoderFn) {
    let _ = CUSTOM_DECODER.set(decoder);
}

/// 图片规范化结果（保留原图与目标尺寸元数据，便于向模型和用户透明汇报缩放信息）。
#[derive(Debug, Clone)]
pub struct NormalizedImage {
    /// 最终发送的 MIME 类型（重编码时统一为 `image/png`）。
    pub mime_type: String,
    /// 最终待 Base64 编码的图像字节。
    pub bytes: Vec<u8>,
    /// 原始解码像素尺寸 `(width, height)`。
    pub orig_dims: Option<(u32, u32)>,
    /// 规范化后像素尺寸 `(width, height)`。
    pub final_dims: Option<(u32, u32)>,
    /// 是否实际执行了降采样或重编码。
    pub resized: bool,
}

/// 将任意常见栅格图片规范化为各主流视觉模型安全接受的尺寸与体积。
///
/// 参数:
/// - `raw_bytes`: 原始图片文件或剪贴板字节
/// - `orig_mime`: 原始 MIME 类型（如 `image/png`、`image/jpeg`）
///
/// 返回:
/// - 规范化后的 [`NormalizedImage`]；若原图已在安全边界内则零拷贝原样返回
pub fn normalize_image_for_llm(raw_bytes: &[u8], orig_mime: &str) -> NormalizedImage {
    let fallback = || NormalizedImage {
        mime_type: orig_mime.to_string(),
        bytes: raw_bytes.to_vec(),
        orig_dims: None,
        final_dims: None,
        resized: false,
    };

    // 1. 按优先级解码原始栅格像素（宿主注入解码器 > image-decode 特性 > 内置 PNG 解码器）
    let Some(raster) = decode_raster(raw_bytes) else {
        return fallback();
    };
    let orig_dims = (raster.width, raster.height);

    // 2. 原图在单边上限、总像素与字节上限之内时直接放行，避免无谓重编码
    let orig_pixels = u64::from(orig_dims.0) * u64::from(orig_dims.1);
    if orig_dims.0 <= MAX_LLM_IMAGE_EDGE
        && orig_dims.1 <= MAX_LLM_IMAGE_EDGE
        && orig_pixels <= MAX_LLM_IMAGE_PIXELS
        && raw_bytes.len() <= MAX_LLM_IMAGE_BYTES
    {
        return NormalizedImage {
            mime_type: orig_mime.to_string(),
            bytes: raw_bytes.to_vec(),
            orig_dims: Some(orig_dims),
            final_dims: Some(orig_dims),
            resized: false,
        };
    }

    // 3. 计算同时满足长边 <= 2000px 与像素总量 <= 2.4MP 的等比目标尺寸
    let (mut target_w, mut target_h) = compute_safe_target(orig_dims.0, orig_dims.1);

    // 4. 等比双线性降采样并编码为紧凑 PNG；若重编码后仍超字节上限则按 0.75 倍迭代收敛
    for _ in 0..4 {
        let scaled = if raster.width != target_w || raster.height != target_h {
            bilinear_resize_rgba(&raster, target_w, target_h)
        } else {
            raster.clone()
        };
        let Ok(encoded) = encode_png(&scaled) else {
            return fallback();
        };
        if encoded.len() <= MAX_LLM_IMAGE_BYTES || target_w.max(target_h) <= 640 {
            return NormalizedImage {
                mime_type: "image/png".to_string(),
                bytes: encoded,
                orig_dims: Some(orig_dims),
                final_dims: Some((target_w, target_h)),
                resized: true,
            };
        }
        target_w = ((target_w as f32 * 0.75).round() as u32).max(1);
        target_h = ((target_h as f32 * 0.75).round() as u32).max(1);
    }

    fallback()
}

/// 根据单边上限与像素预算计算等比目标宽高。
///
/// 参数:
/// - `width`: 原始宽度
/// - `height`: 原始高度
///
/// 返回:
/// - 安全目标宽高 `(target_w, target_h)`
pub fn compute_safe_target(width: u32, height: u32) -> (u32, u32) {
    let w = width.max(1) as f64;
    let h = height.max(1) as f64;
    let edge_scale = (MAX_LLM_IMAGE_EDGE as f64 / w.max(h)).min(1.0);
    let area_scale = ((MAX_LLM_IMAGE_PIXELS as f64) / (w * h)).sqrt().min(1.0);
    let scale = edge_scale.min(area_scale);
    let tw = (w * scale).round().max(1.0) as u32;
    let th = (h * scale).round().max(1.0) as u32;
    (tw.min(MAX_LLM_IMAGE_EDGE), th.min(MAX_LLM_IMAGE_EDGE))
}

/// 解码任意受支持的栅格图片为统一 RGBA8888 结构。
fn decode_raster(raw_bytes: &[u8]) -> Option<DecodedRaster> {
    if let Some(custom) = CUSTOM_DECODER.get()
        && let Some(r) = custom(raw_bytes)
        && r.width > 0
        && r.height > 0
        && r.rgba.len()
            == (r.width as usize)
                .saturating_mul(r.height as usize)
                .saturating_mul(4)
    {
        return Some(r);
    }
    #[cfg(feature = "image-decode")]
    if let Ok(dyn_img) = image::load_from_memory(raw_bytes) {
        let rgba_img = dyn_img.to_rgba8();
        let (width, height) = rgba_img.dimensions();
        let rgba = rgba_img.into_raw();
        let transparent = has_transparency(&rgba);
        if width > 0 && height > 0 {
            return Some(DecodedRaster {
                width,
                height,
                rgba,
                transparent,
            });
        }
    }
    decode_png_builtin(raw_bytes)
}

/// 内置纯 Rust PNG 解码兜底（确保无外部图像依赖时仍支持完整 PNG 缩放）。
fn decode_png_builtin(raw_bytes: &[u8]) -> Option<DecodedRaster> {
    let mut decoder = png::Decoder::new(Cursor::new(raw_bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let buf_len = reader.output_buffer_size()?;
    let mut buf = vec![0u8; buf_len];
    let info = reader.next_frame(&mut buf).ok()?;
    let frame = &buf[..info.buffer_size()];
    let pixel_count = (info.width as usize).checked_mul(info.height as usize)?;
    let mut rgba = Vec::with_capacity(pixel_count.checked_mul(4)?);
    match info.color_type {
        png::ColorType::Rgba => rgba.extend_from_slice(frame),
        png::ColorType::Rgb => {
            for px in frame.as_chunks::<3>().0 {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for px in frame.as_chunks::<2>().0 {
                rgba.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
        }
        png::ColorType::Grayscale => {
            for &g in frame {
                rgba.extend_from_slice(&[g, g, g, 255]);
            }
        }
        png::ColorType::Indexed => return None,
    }
    if info.width == 0 || info.height == 0 || rgba.len() != pixel_count * 4 {
        return None;
    }
    let transparent = has_transparency(&rgba);
    Some(DecodedRaster {
        width: info.width,
        height: info.height,
        rgba,
        transparent,
    })
}

fn has_transparency(rgba: &[u8]) -> bool {
    rgba.as_chunks::<4>().0.iter().any(|px| px[3] < 255)
}

/// 纯 Rust 双线性重采样（零第三方依赖，满足视觉模型降采样清晰度要求）。
fn bilinear_resize_rgba(src: &DecodedRaster, dst_w: u32, dst_h: u32) -> DecodedRaster {
    let sw = src.width as usize;
    let sh = src.height as usize;
    let dw = dst_w.max(1) as usize;
    let dh = dst_h.max(1) as usize;
    let mut out = vec![0u8; dw * dh * 4];

    let x_scale = sw as f32 / dw as f32;
    let y_scale = sh as f32 / dh as f32;

    for dy in 0..dh {
        let sy = ((dy as f32 + 0.5) * y_scale - 0.5).clamp(0.0, (sh - 1) as f32);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let fy = sy - y0 as f32;
        let row0 = y0 * sw * 4;
        let row1 = y1 * sw * 4;
        let out_row = dy * dw * 4;

        for dx in 0..dw {
            let sx = ((dx as f32 + 0.5) * x_scale - 0.5).clamp(0.0, (sw - 1) as f32);
            let x0 = sx.floor() as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let fx = sx - x0 as f32;

            let i00 = row0 + x0 * 4;
            let i10 = row0 + x1 * 4;
            let i01 = row1 + x0 * 4;
            let i11 = row1 + x1 * 4;
            let o = out_row + dx * 4;

            for c in 0..4 {
                let top = src.rgba[i00 + c] as f32 * (1.0 - fx) + src.rgba[i10 + c] as f32 * fx;
                let bot = src.rgba[i01 + c] as f32 * (1.0 - fx) + src.rgba[i11 + c] as f32 * fx;
                let val = top * (1.0 - fy) + bot * fy;
                out[o + c] = val.round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    DecodedRaster {
        width: dw as u32,
        height: dh as u32,
        rgba: out,
        transparent: src.transparent,
    }
}

/// 将 `DecodedRaster` 编码为紧凑 PNG 字节（不透明图像自动剔除 Alpha 通道缩小 25% 体积）。
fn encode_png(raster: &DecodedRaster) -> Result<Vec<u8>, png::EncodingError> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, raster.width, raster.height);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    if raster.transparent {
        encoder.set_color(png::ColorType::Rgba);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&raster.rgba)?;
    } else {
        encoder.set_color(png::ColorType::Rgb);
        let mut rgb = Vec::with_capacity(raster.width as usize * raster.height as usize * 3);
        for px in raster.rgba.as_chunks::<4>().0 {
            rgb.extend_from_slice(&px[..3]);
        }
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&rgb)?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_solid_png(w: u32, h: u32) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut enc = png::Encoder::new(&mut buf, w, h);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let mut writer = enc.write_header().unwrap();
        let row = vec![0x44u8; w as usize * 3];
        let mut data = Vec::with_capacity(row.len() * h as usize);
        for _ in 0..h {
            data.extend_from_slice(&row);
        }
        writer.write_image_data(&data).unwrap();
        drop(writer);
        buf
    }

    #[test]
    fn keeps_normal_desktop_screenshot_untouched() {
        let png = make_solid_png(1440, 900);
        let norm = normalize_image_for_llm(&png, "image/png");
        assert!(!norm.resized);
        assert_eq!(norm.orig_dims, Some((1440, 900)));
        assert_eq!(norm.final_dims, Some((1440, 900)));
        assert_eq!(norm.bytes.len(), png.len());
    }

    #[test]
    fn downscales_ultra_tall_mobile_full_screenshot_safely() {
        let png = make_solid_png(1170, 9990);
        let norm = normalize_image_for_llm(&png, "image/png");
        assert!(norm.resized);
        assert_eq!(norm.orig_dims, Some((1170, 9990)));
        let (fw, fh) = norm.final_dims.expect("final dims");
        assert!(fw <= MAX_LLM_IMAGE_EDGE);
        assert!(fh <= MAX_LLM_IMAGE_EDGE);
        assert_eq!(fh, MAX_LLM_IMAGE_EDGE);
        assert!((220..=250).contains(&fw));
        assert!(norm.bytes.len() <= MAX_LLM_IMAGE_BYTES);
    }
}
