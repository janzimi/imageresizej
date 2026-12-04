use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::Path;

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{GrayImage, ImageFormat, RgbImage};
use lopdf::content::Content;
use lopdf::{Dictionary, Document, Object, ObjectId};
use rayon::prelude::*;

use crate::config::ResolvedLanguage;
use crate::to_fs_path;

const MAX_DECOMPRESSED_BYTES: usize = 256 * 1024 * 1024;
const MAX_FORM_DEPTH: usize = 16;
const MAX_STATE_STACK: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PdfCompressOptions {
    pub dpi: u32,
    pub quality: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PdfCompressOutcome {
    Compressed {
        bytes: Vec<u8>,
        original_bytes: u64,
        compressed_bytes: u64,
        images_optimized: usize,
    },
    NotSmaller {
        original_bytes: u64,
        candidate_bytes: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PdfFilter {
    Flate,
    Dct,
}

#[derive(Debug, Clone)]
enum PdfColorSpace {
    Gray,
    Rgb,
    Cmyk,
    Indexed {
        base_channels: usize,
        hival: u8,
        palette: Vec<u8>,
    },
}

#[derive(Debug, Clone, Copy)]
struct FlateParms {
    predictor: u32,
    colors: Option<usize>,
    bpc: usize,
    columns: Option<usize>,
}

struct SmaskJob<'a> {
    id: ObjectId,
    width: u32,
    height: u32,
    bpc: usize,
    filters: Vec<PdfFilter>,
    flate_parms: Option<FlateParms>,
    raw_content: &'a [u8],
    orig_len: usize,
}

struct ImageJob<'a> {
    id: ObjectId,
    width: u32,
    height: u32,
    bpc: usize,
    color_space: PdfColorSpace,
    preserve_color_space: bool,
    invert_cmyk: bool,
    filters: Vec<PdfFilter>,
    flate_parms: Option<FlateParms>,
    raw_content: &'a [u8],
    orig_len: usize,
    display_pt: Option<(f64, f64)>,
    smask: Option<SmaskJob<'a>>,
}

struct UpdatedSmask {
    id: ObjectId,
    width: u32,
    height: u32,
    flate_bytes: Vec<u8>,
}

struct CompressedImage {
    id: ObjectId,
    width: u32,
    height: u32,
    cs_name: &'static [u8],
    preserve_color_space: bool,
    jpeg_bytes: Vec<u8>,
    updated_smask: Option<UpdatedSmask>,
}

enum DecodedRaster {
    Rgb(RgbImage),
    Gray(GrayImage),
}

impl DecodedRaster {
    fn dimensions(&self) -> (u32, u32) {
        match self {
            DecodedRaster::Rgb(img) => img.dimensions(),
            DecodedRaster::Gray(img) => img.dimensions(),
        }
    }

    fn downscale_to_fit(self, max_w: u32, max_h: u32) -> (Self, bool) {
        let (w, h) = self.dimensions();
        if w == 0 || h == 0 || (w <= max_w && h <= max_h) {
            return (self, false);
        }

        let scale = (max_w as f64 / w as f64).max(max_h as f64 / h as f64);
        if !scale.is_finite() || scale >= 1.0 {
            return (self, false);
        }

        let new_w = ((w as f64 * scale).round() as u32).clamp(1, w);
        let new_h = ((h as f64 * scale).round() as u32).clamp(1, h);
        if new_w == w && new_h == h {
            return (self, false);
        }

        let resized = match self {
            DecodedRaster::Rgb(img) => {
                DecodedRaster::Rgb(image::imageops::resize(&img, new_w, new_h, FilterType::Lanczos3))
            }
            DecodedRaster::Gray(img) => DecodedRaster::Gray(image::imageops::resize(
                &img,
                new_w,
                new_h,
                FilterType::Lanczos3,
            )),
        };
        (resized, true)
    }

    fn encode_jpeg(&self, quality: u8) -> Option<(Vec<u8>, &'static [u8])> {
        let mut out = Vec::new();
        let encoder = JpegEncoder::new_with_quality(&mut out, quality);
        match self {
            DecodedRaster::Rgb(img) => {
                img.write_with_encoder(encoder).ok()?;
                Some((out, b"DeviceRGB"))
            }
            DecodedRaster::Gray(img) => {
                img.write_with_encoder(encoder).ok()?;
                Some((out, b"DeviceGray"))
            }
        }
    }
}

fn tr(lang: ResolvedLanguage, ru: &'static str, en: &'static str) -> &'static str {
    match lang {
        ResolvedLanguage::Ru => ru,
        ResolvedLanguage::En => en,
    }
}

pub fn format_compressed_stem(stem: &str, dpi: u32, quality: u8) -> String {
    format!("{stem}_{dpi}_{quality}")
}

fn object_as_f64(obj: &Object) -> Option<f64> {
    match obj {
        Object::Integer(v) => Some(*v as f64),
        Object::Real(v) => Some(*v as f64),
        _ => None,
    }
}

fn mat_mul(m2: [f64; 6], m1: [f64; 6]) -> [f64; 6] {
    [
        m2[0] * m1[0] + m2[1] * m1[2],
        m2[0] * m1[1] + m2[1] * m1[3],
        m2[2] * m1[0] + m2[3] * m1[2],
        m2[2] * m1[1] + m2[3] * m1[3],
        m2[4] * m1[0] + m2[5] * m1[2] + m1[4],
        m2[4] * m1[1] + m2[5] * m1[3] + m1[5],
    ]
}

fn resolve_obj<'a>(doc: &'a Document, mut obj: &'a Object) -> Option<&'a Object> {
    for _ in 0..8 {
        match obj {
            Object::Reference(id) => {
                obj = doc.get_object(*id).ok()?;
            }
            other => return Some(other),
        }
    }
    None
}

fn get_page_resources_dict(doc: &Document, page_id: ObjectId) -> Option<&Dictionary> {
    let mut current_id = Some(page_id);
    for _ in 0..16 {
        let id = current_id?;
        let dict = doc.get_object(id).ok()?.as_dict().ok()?;
        if let Ok(res_obj) = dict.get(b"Resources")
            && let Some(res_dict) = resolve_obj(doc, res_obj).and_then(|o| o.as_dict().ok())
        {
            return Some(res_dict);
        }
        current_id = dict.get(b"Parent").ok().and_then(|o| o.as_reference().ok());
    }
    None
}

fn parse_matrix(obj: &Object) -> Option<[f64; 6]> {
    let arr = obj.as_array().ok()?;
    if arr.len() != 6 {
        return None;
    }
    let mut m = [0.0f64; 6];
    for (slot, item) in m.iter_mut().zip(arr.iter()) {
        let v = object_as_f64(item)?;
        if !v.is_finite() {
            return None;
        }
        *slot = v;
    }
    Some(m)
}

#[allow(clippy::too_many_arguments)]
fn walk_content_stream(
    doc: &Document,
    bytes: &[u8],
    resources: Option<&Dictionary>,
    initial_ctm: [f64; 6],
    user_unit: f64,
    usage: &mut HashMap<ObjectId, (f64, f64)>,
    visited_forms: &mut HashSet<ObjectId>,
    depth: usize,
) {
    let Ok(content) = Content::decode(bytes) else {
        return;
    };

    let mut stack = Vec::with_capacity(8);
    stack.push(initial_ctm);
    let mut overflow_depth: usize = 0;

    for op in &content.operations {
        match op.operator.as_str() {
            "q" => {
                if overflow_depth == 0
                    && stack.len() < MAX_STATE_STACK
                    && let Some(&top) = stack.last()
                {
                    stack.push(top);
                } else {
                    overflow_depth = overflow_depth.saturating_add(1);
                }
            }
            "Q" => {
                if overflow_depth > 0 {
                    overflow_depth -= 1;
                } else if stack.len() > 1 {
                    stack.pop();
                }
            }
            "cm" if op.operands.len() == 6 && overflow_depth == 0 => {
                let mut m = [0.0f64; 6];
                let mut valid = true;
                for (slot, operand) in m.iter_mut().zip(op.operands.iter()) {
                    if let Some(v) = object_as_f64(operand)
                        && v.is_finite()
                    {
                        *slot = v;
                    } else {
                        valid = false;
                        break;
                    }
                }
                if valid && let Some(top) = stack.last_mut() {
                    *top = mat_mul(m, *top);
                }
            }
            "Do" if overflow_depth == 0 => {
                let Some(Object::Name(name)) = op.operands.first() else {
                    continue;
                };
                let Some(res_dict) = resources else {
                    continue;
                };
                let Some(xobjects) = res_dict
                    .get(b"XObject")
                    .ok()
                    .and_then(|o| resolve_obj(doc, o))
                    .and_then(|o| o.as_dict().ok())
                else {
                    continue;
                };
                let Some(xobj_id) = xobjects
                    .get(name)
                    .ok()
                    .and_then(|o| o.as_reference().ok())
                else {
                    continue;
                };
                let Some(stream) = doc.get_object(xobj_id).ok().and_then(|o| o.as_stream().ok())
                else {
                    continue;
                };
                let Some(subtype) = stream
                    .dict
                    .get(b"Subtype")
                    .ok()
                    .and_then(|o| resolve_obj(doc, o))
                    .and_then(|o| o.as_name().ok())
                else {
                    continue;
                };

                let ctm = *stack.last().unwrap_or(&initial_ctm);
                if subtype == b"Image" {
                    let w_pt = (ctm[0].hypot(ctm[1]) * user_unit).abs();
                    let h_pt = (ctm[2].hypot(ctm[3]) * user_unit).abs();
                    if w_pt.is_finite() && h_pt.is_finite() && w_pt > 0.0 && h_pt > 0.0 {
                        usage
                            .entry(xobj_id)
                            .and_modify(|(mw, mh)| {
                                *mw = mw.max(w_pt);
                                *mh = mh.max(h_pt);
                            })
                            .or_insert((w_pt, h_pt));
                    }
                } else if subtype == b"Form"
                    && depth < MAX_FORM_DEPTH
                    && visited_forms.insert(xobj_id)
                {
                    let form_ctm = stream
                        .dict
                        .get(b"Matrix")
                        .ok()
                        .and_then(|o| resolve_obj(doc, o))
                        .and_then(parse_matrix)
                        .map_or(ctm, |m| mat_mul(m, ctm));
                    let form_res = stream
                        .dict
                        .get(b"Resources")
                        .ok()
                        .and_then(|o| resolve_obj(doc, o))
                        .and_then(|o| o.as_dict().ok())
                        .or(resources);
                    let form_bytes = if stream.dict.get(b"Filter").is_err() {
                        Some(stream.content.clone())
                    } else {
                        stream.decompressed_content().ok()
                    };
                    if let Some(fb) = form_bytes {
                        walk_content_stream(
                            doc,
                            &fb,
                            form_res,
                            form_ctm,
                            user_unit,
                            usage,
                            visited_forms,
                            depth + 1,
                        );
                    }
                    visited_forms.remove(&xobj_id);
                }
            }
            _ => {}
        }
    }
}

fn collect_image_display_sizes(doc: &Document) -> HashMap<ObjectId, (f64, f64)> {
    let mut usage = HashMap::new();
    let mut visited_forms = HashSet::new();

    for page_id in doc.get_pages().into_values() {
        let page_bytes = doc.get_page_content(page_id);
        if page_bytes.is_empty() {
            continue;
        }
        let user_unit = doc
            .get_object(page_id)
            .ok()
            .and_then(|o| o.as_dict().ok())
            .and_then(|d| d.get(b"UserUnit").ok())
            .and_then(|o| resolve_obj(doc, o))
            .and_then(object_as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(1.0);
        let resources = get_page_resources_dict(doc, page_id);
        walk_content_stream(
            doc,
            &page_bytes,
            resources,
            [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            user_unit,
            &mut usage,
            &mut visited_forms,
            0,
        );
    }

    usage
}

fn parse_filter_name(name: &[u8]) -> Option<PdfFilter> {
    match name {
        b"FlateDecode" | b"Fl" => Some(PdfFilter::Flate),
        b"DCTDecode" | b"DCT" => Some(PdfFilter::Dct),
        _ => None,
    }
}

fn extract_filters(doc: &Document, dict: &Dictionary) -> Option<Vec<PdfFilter>> {
    let Ok(filter_obj) = dict.get(b"Filter") else {
        return Some(Vec::new());
    };
    let resolved = resolve_obj(doc, filter_obj)?;
    match resolved {
        Object::Name(name) => Some(vec![parse_filter_name(name)?]),
        Object::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let name = resolve_obj(doc, item)?.as_name().ok()?;
                out.push(parse_filter_name(name)?);
            }
            Some(out)
        }
        _ => None,
    }
}

fn decode_parms_at<'a>(
    doc: &'a Document,
    dict: &'a Dictionary,
    filter_index: usize,
) -> Option<&'a Dictionary> {
    let parms_obj = dict.get(b"DecodeParms").ok()?;
    let resolved = resolve_obj(doc, parms_obj)?;
    match resolved {
        Object::Dictionary(d) if filter_index == 0 => Some(d),
        Object::Array(arr) => {
            let item = arr.get(filter_index)?;
            resolve_obj(doc, item)?.as_dict().ok()
        }
        _ => None,
    }
}

fn extract_flate_parms(
    doc: &Document,
    dict: &Dictionary,
    filter_index: usize,
) -> Option<FlateParms> {
    let parms_dict = decode_parms_at(doc, dict, filter_index)?;

    let predictor = parms_dict
        .get(b"Predictor")
        .ok()
        .and_then(|o| resolve_obj(doc, o))
        .and_then(|o| o.as_i64().ok())
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(1);
    let colors = parms_dict
        .get(b"Colors")
        .ok()
        .and_then(|o| resolve_obj(doc, o))
        .and_then(|o| o.as_i64().ok())
        .and_then(|v| usize::try_from(v).ok());
    let bpc = parms_dict
        .get(b"BitsPerComponent")
        .ok()
        .and_then(|o| resolve_obj(doc, o))
        .and_then(|o| o.as_i64().ok())
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(8);
    let columns = parms_dict
        .get(b"Columns")
        .ok()
        .and_then(|o| resolve_obj(doc, o))
        .and_then(|o| o.as_i64().ok())
        .and_then(|v| usize::try_from(v).ok());

    Some(FlateParms {
        predictor,
        colors,
        bpc,
        columns,
    })
}

fn dct_has_zero_color_transform(doc: &Document, dict: &Dictionary, dct_index: usize) -> bool {
    let Some(parms_dict) = decode_parms_at(doc, dict, dct_index) else {
        return false;
    };
    parms_dict
        .get(b"ColorTransform")
        .ok()
        .and_then(|o| resolve_obj(doc, o))
        .and_then(|o| o.as_i64().ok())
        == Some(0)
}

fn smask_has_matte(doc: &Document, dict: &Dictionary) -> bool {
    let Ok(smask_obj) = dict.get(b"SMask") else {
        return false;
    };
    resolve_obj(doc, smask_obj)
        .and_then(|o| o.as_stream().ok())
        .is_some_and(|s| s.dict.get(b"Matte").is_ok())
}

fn decompress_zlib_limited(input: &[u8], max_bytes: usize) -> Option<Vec<u8>> {
    let mut decoder = ZlibDecoder::new(input).take((max_bytes as u64).saturating_add(1));
    let mut out = Vec::new();
    decoder.read_to_end(&mut out).ok()?;
    if out.len() > max_bytes {
        return None;
    }
    Some(out)
}

fn icc_range_is_unit(doc: &Document, dict: &Dictionary, channels: usize) -> bool {
    let Ok(range_obj) = dict.get(b"Range") else {
        return true;
    };
    let Some(arr) = resolve_obj(doc, range_obj).and_then(|o| o.as_array().ok()) else {
        return false;
    };
    if arr.len() != channels * 2 {
        return false;
    }
    for pair in arr.as_chunks::<2>().0 {
        let Some(rmin) = resolve_obj(doc, &pair[0]).and_then(object_as_f64) else {
            return false;
        };
        let Some(rmax) = resolve_obj(doc, &pair[1]).and_then(object_as_f64) else {
            return false;
        };
        if (rmin - 0.0).abs() > 1e-4 || (rmax - 1.0).abs() > 1e-4 {
            return false;
        }
    }
    true
}

fn parse_color_space(doc: &Document, obj: &Object) -> Option<(PdfColorSpace, bool)> {
    let resolved = resolve_obj(doc, obj)?;
    match resolved {
        Object::Name(name) => match name.as_slice() {
            b"DeviceRGB" | b"RGB" => Some((PdfColorSpace::Rgb, false)),
            b"DeviceGray" | b"G" => Some((PdfColorSpace::Gray, false)),
            b"DeviceCMYK" | b"CMYK" => Some((PdfColorSpace::Cmyk, false)),
            _ => None,
        },
        Object::Array(arr) => {
            let cs_name = resolve_obj(doc, arr.first()?)?.as_name().ok()?;
            match cs_name {
                b"DeviceRGB" | b"RGB" => Some((PdfColorSpace::Rgb, false)),
                b"CalRGB" => Some((PdfColorSpace::Rgb, true)),
                b"DeviceGray" | b"G" => Some((PdfColorSpace::Gray, false)),
                b"CalGray" => Some((PdfColorSpace::Gray, true)),
                b"DeviceCMYK" | b"CMYK" => Some((PdfColorSpace::Cmyk, false)),
                b"ICCBased" => {
                    let icc_stream = resolve_obj(doc, arr.get(1)?)?.as_stream().ok()?;
                    let n = icc_stream
                        .dict
                        .get(b"N")
                        .ok()
                        .and_then(|o| resolve_obj(doc, o))
                        .and_then(|o| o.as_i64().ok())?;
                    match n {
                        1 if icc_range_is_unit(doc, &icc_stream.dict, 1) => {
                            Some((PdfColorSpace::Gray, true))
                        }
                        3 if icc_range_is_unit(doc, &icc_stream.dict, 3) => {
                            Some((PdfColorSpace::Rgb, true))
                        }
                        4 if icc_range_is_unit(doc, &icc_stream.dict, 4) => {
                            Some((PdfColorSpace::Cmyk, false))
                        }
                        _ => None,
                    }
                }
                b"Indexed" | b"I" => {
                    let (base, _) = parse_color_space(doc, arr.get(1)?)?;
                    let base_channels = match base {
                        PdfColorSpace::Gray => 1,
                        PdfColorSpace::Rgb => 3,
                        _ => return None,
                    };
                    let hival = resolve_obj(doc, arr.get(2)?)?.as_i64().ok()?;
                    if !(0..=255).contains(&hival) {
                        return None;
                    }
                    let hival_u8 = hival as u8;
                    let needed = (hival as usize + 1) * base_channels;
                    let lookup = resolve_obj(doc, arr.get(3)?)?;
                    let palette = match lookup {
                        Object::String(bytes, _) => bytes.clone(),
                        Object::Stream(s) => {
                            let filters = extract_filters(doc, &s.dict)?;
                            match filters.as_slice() {
                                [] => s.content.clone(),
                                [PdfFilter::Flate] => {
                                    decompress_zlib_limited(&s.content, needed + 4096)?
                                }
                                _ => return None,
                            }
                        }
                        _ => return None,
                    };
                    if palette.len() < needed {
                        return None;
                    }
                    Some((
                        PdfColorSpace::Indexed {
                            base_channels,
                            hival: hival_u8,
                            palette,
                        },
                        false,
                    ))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn check_decode_array(
    doc: &Document,
    dict: &Dictionary,
    channels: usize,
    allow_inverted_cmyk: bool,
) -> Option<bool> {
    let Ok(decode_obj) = dict.get(b"Decode") else {
        return Some(false);
    };
    let arr = resolve_obj(doc, decode_obj)?.as_array().ok()?;
    if arr.len() != channels * 2 {
        return None;
    }

    let mut all_standard = true;
    let mut all_inverted = true;
    for pair in arr.as_chunks::<2>().0 {
        let dmin = object_as_f64(&pair[0])?;
        let dmax = object_as_f64(&pair[1])?;
        if (dmin - 0.0).abs() > 1e-4 || (dmax - 1.0).abs() > 1e-4 {
            all_standard = false;
        }
        if (dmin - 1.0).abs() > 1e-4 || (dmax - 0.0).abs() > 1e-4 {
            all_inverted = false;
        }
    }

    if all_standard {
        Some(false)
    } else if allow_inverted_cmyk && channels == 4 && all_inverted {
        Some(true)
    } else {
        None
    }
}

fn paeth_predictor(a: u8, b: u8, c: u8) -> u8 {
    let a = a as i32;
    let b = b as i32;
    let c = c as i32;
    let p = a + b - c;
    let pa = (p - a).abs();
    let pb = (p - b).abs();
    let pc = (p - c).abs();
    if pa <= pb && pa <= pc {
        a as u8
    } else if pb <= pc {
        b as u8
    } else {
        c as u8
    }
}

fn unfilter_png(data: &[u8], height: usize, row_bytes: usize, bpp: usize) -> Option<Vec<u8>> {
    let stride = row_bytes.checked_add(1)?;
    let total_in = stride.checked_mul(height)?;
    if data.len() < total_in {
        return None;
    }

    let total_out = row_bytes.checked_mul(height)?;
    let mut out = vec![0u8; total_out];

    for y in 0..height {
        let src_start = y * stride;
        let filter_type = data[src_start];
        let src = &data[src_start + 1..src_start + 1 + row_bytes];
        let dst_start = y * row_bytes;

        for x in 0..row_bytes {
            let left = if x >= bpp {
                out[dst_start + x - bpp]
            } else {
                0
            };
            let up = if y > 0 {
                out[dst_start - row_bytes + x]
            } else {
                0
            };
            let up_left = if y > 0 && x >= bpp {
                out[dst_start - row_bytes + x - bpp]
            } else {
                0
            };

            let val = match filter_type {
                0 => src[x],
                1 => src[x].wrapping_add(left),
                2 => src[x].wrapping_add(up),
                3 => src[x].wrapping_add(((left as u16 + up as u16) / 2) as u8),
                4 => src[x].wrapping_add(paeth_predictor(left, up, up_left)),
                _ => return None,
            };
            out[dst_start + x] = val;
        }
    }

    Some(out)
}

fn unfilter_tiff_8(data: &[u8], height: usize, row_bytes: usize, colors: usize) -> Option<Vec<u8>> {
    let total = row_bytes.checked_mul(height)?;
    if data.len() < total {
        return None;
    }

    let mut out = data[..total].to_vec();
    for y in 0..height {
        let row = &mut out[y * row_bytes..(y + 1) * row_bytes];
        for x in colors..row_bytes {
            row[x] = row[x].wrapping_add(row[x - colors]);
        }
    }

    Some(out)
}

fn decode_flate_pixels(
    compressed: &[u8],
    parms: Option<FlateParms>,
    width: u32,
    height: u32,
    image_channels: usize,
    image_bpc: usize,
) -> Option<Vec<u8>> {
    let height_usize = height as usize;
    if width == 0 || height_usize == 0 || image_channels == 0 || image_bpc != 8 {
        return None;
    }

    let expected_image_row = (width as usize).checked_mul(image_channels)?;
    let expected_bytes = expected_image_row.checked_mul(height_usize)?;
    if expected_bytes == 0 || expected_bytes > MAX_DECOMPRESSED_BYTES {
        return None;
    }

    let predictor = parms.map_or(1, |p| p.predictor);
    if predictor == 1 {
        let decompressed =
            decompress_zlib_limited(compressed, expected_bytes.saturating_add(4096))?;
        if decompressed.len() < expected_bytes {
            return None;
        }
        return Some(decompressed[..expected_bytes].to_vec());
    }

    let p = parms?;
    if p.bpc != 8 {
        return None;
    }

    let colors = p.colors.unwrap_or(1);
    let columns = p.columns.unwrap_or(1);
    if colors == 0 || columns == 0 {
        return None;
    }

    let pred_row_bytes = columns.checked_mul(colors)?;
    if !expected_bytes.is_multiple_of(pred_row_bytes) {
        return None;
    }
    let pred_rows = expected_bytes / pred_row_bytes;

    let is_png = (10..=15).contains(&predictor);
    let in_row = if is_png {
        pred_row_bytes.checked_add(1)?
    } else {
        pred_row_bytes
    };
    let expected_in = in_row.checked_mul(pred_rows)?;
    if expected_in == 0 || expected_in > MAX_DECOMPRESSED_BYTES {
        return None;
    }

    let decompressed = decompress_zlib_limited(compressed, expected_in.saturating_add(4096))?;
    if is_png {
        if decompressed.len() != expected_in {
            return None;
        }
        unfilter_png(&decompressed, pred_rows, pred_row_bytes, colors)
    } else if predictor == 2 {
        if decompressed.len() < expected_in {
            return None;
        }
        unfilter_tiff_8(&decompressed, pred_rows, pred_row_bytes, colors)
    } else {
        None
    }
}

fn decode_raw_to_raster(
    raw: &[u8],
    width: u32,
    height: u32,
    cs: &PdfColorSpace,
    invert_cmyk: bool,
) -> Option<DecodedRaster> {
    let pixel_count = (width as usize).checked_mul(height as usize)?;
    match cs {
        PdfColorSpace::Gray => {
            if raw.len() < pixel_count {
                return None;
            }
            let img = GrayImage::from_raw(width, height, raw[..pixel_count].to_vec())?;
            Some(DecodedRaster::Gray(img))
        }
        PdfColorSpace::Rgb => {
            let needed = pixel_count.checked_mul(3)?;
            if raw.len() < needed {
                return None;
            }
            let img = RgbImage::from_raw(width, height, raw[..needed].to_vec())?;
            Some(DecodedRaster::Rgb(img))
        }
        PdfColorSpace::Cmyk => {
            let needed = pixel_count.checked_mul(4)?;
            if raw.len() < needed {
                return None;
            }
            let mut rgb = Vec::with_capacity(pixel_count.checked_mul(3)?);
            for px in raw[..needed].as_chunks::<4>().0 {
                let (c, m, y, k) = if invert_cmyk {
                    (255 - px[0], 255 - px[1], 255 - px[2], 255 - px[3])
                } else {
                    (px[0], px[1], px[2], px[3])
                };
                let inv_k = (255 - k) as u16;
                let r = (((255 - c) as u16 * inv_k + 127) / 255) as u8;
                let g = (((255 - m) as u16 * inv_k + 127) / 255) as u8;
                let b = (((255 - y) as u16 * inv_k + 127) / 255) as u8;
                rgb.push(r);
                rgb.push(g);
                rgb.push(b);
            }
            let img = RgbImage::from_raw(width, height, rgb)?;
            Some(DecodedRaster::Rgb(img))
        }
        PdfColorSpace::Indexed {
            base_channels,
            hival,
            palette,
        } => {
            if raw.len() < pixel_count {
                return None;
            }
            if *base_channels == 1 {
                let mut gray = Vec::with_capacity(pixel_count);
                for &idx in &raw[..pixel_count] {
                    gray.push(*palette.get(idx.min(*hival) as usize)?);
                }
                let img = GrayImage::from_raw(width, height, gray)?;
                Some(DecodedRaster::Gray(img))
            } else if *base_channels == 3 {
                let mut rgb = Vec::with_capacity(pixel_count.checked_mul(3)?);
                for &idx in &raw[..pixel_count] {
                    let base = (idx.min(*hival) as usize) * 3;
                    let slice = palette.get(base..base + 3)?;
                    rgb.extend_from_slice(slice);
                }
                let img = RgbImage::from_raw(width, height, rgb)?;
                Some(DecodedRaster::Rgb(img))
            } else {
                None
            }
        }
    }
}

fn decode_image_job(job: &ImageJob<'_>) -> Option<DecodedRaster> {
    let raw_channels = match &job.color_space {
        PdfColorSpace::Gray | PdfColorSpace::Indexed { .. } => 1,
        PdfColorSpace::Rgb => 3,
        PdfColorSpace::Cmyk => 4,
    };

    match job.filters.as_slice() {
        [PdfFilter::Dct] => {
            let img = image::load_from_memory_with_format(job.raw_content, ImageFormat::Jpeg).ok()?;
            match job.color_space {
                PdfColorSpace::Gray => Some(DecodedRaster::Gray(img.to_luma8())),
                PdfColorSpace::Rgb => Some(DecodedRaster::Rgb(img.to_rgb8())),
                _ => None,
            }
        }
        [PdfFilter::Flate, PdfFilter::Dct] => {
            let jpeg_bytes = decompress_zlib_limited(job.raw_content, MAX_DECOMPRESSED_BYTES)?;
            let img = image::load_from_memory_with_format(&jpeg_bytes, ImageFormat::Jpeg).ok()?;
            match job.color_space {
                PdfColorSpace::Gray => Some(DecodedRaster::Gray(img.to_luma8())),
                PdfColorSpace::Rgb => Some(DecodedRaster::Rgb(img.to_rgb8())),
                _ => None,
            }
        }
        [PdfFilter::Flate] if job.bpc == 8 => {
            let raw = decode_flate_pixels(
                job.raw_content,
                job.flate_parms,
                job.width,
                job.height,
                raw_channels,
                job.bpc,
            )?;
            decode_raw_to_raster(&raw, job.width, job.height, &job.color_space, job.invert_cmyk)
        }
        [] if job.bpc == 8 => decode_raw_to_raster(
            job.raw_content,
            job.width,
            job.height,
            &job.color_space,
            job.invert_cmyk,
        ),
        _ => None,
    }
}

fn resize_smask_job(smask: &SmaskJob<'_>, target_w: u32, target_h: u32) -> Option<UpdatedSmask> {
    if smask.bpc != 8 {
        return None;
    }
    let new_w = smask.width.min(target_w).max(1);
    let new_h = smask.height.min(target_h).max(1);
    if new_w == smask.width && new_h == smask.height {
        return None;
    }

    let decoded_buf;
    let raw: &[u8] = match smask.filters.as_slice() {
        [PdfFilter::Flate] => {
            decoded_buf = decode_flate_pixels(
                smask.raw_content,
                smask.flate_parms,
                smask.width,
                smask.height,
                1,
                8,
            )?;
            &decoded_buf
        }
        [] => smask.raw_content,
        _ => return None,
    };

    let pixel_count = (smask.width as usize).checked_mul(smask.height as usize)?;
    if raw.len() < pixel_count {
        return None;
    }

    let gray = GrayImage::from_raw(smask.width, smask.height, raw[..pixel_count].to_vec())?;
    let resized = image::imageops::resize(&gray, new_w, new_h, FilterType::Lanczos3);

    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(resized.as_raw()).ok()?;
    let flate_bytes = encoder.finish().ok()?;
    if flate_bytes.len() >= smask.orig_len {
        return None;
    }

    Some(UpdatedSmask {
        id: smask.id,
        width: new_w,
        height: new_h,
        flate_bytes,
    })
}

fn process_image_job(job: ImageJob<'_>, dpi: u32, quality: u8) -> Option<CompressedImage> {
    let decoded = decode_image_job(&job)?;
    let (raster, resized) = if let Some((w_pt, h_pt)) = job.display_pt {
        let max_w = ((w_pt / 72.0) * dpi as f64).ceil().max(1.0) as u32;
        let max_h = ((h_pt / 72.0) * dpi as f64).ceil().max(1.0) as u32;
        decoded.downscale_to_fit(max_w, max_h)
    } else {
        (decoded, false)
    };

    let (new_w, new_h) = raster.dimensions();
    let (jpeg_bytes, cs_name) = raster.encode_jpeg(quality)?;
    if jpeg_bytes.len() >= job.orig_len {
        return None;
    }

    let updated_smask = if resized {
        job.smask
            .as_ref()
            .and_then(|s| resize_smask_job(s, new_w, new_h))
    } else {
        None
    };

    Some(CompressedImage {
        id: job.id,
        width: new_w,
        height: new_h,
        cs_name,
        preserve_color_space: job.preserve_color_space,
        jpeg_bytes,
        updated_smask,
    })
}

fn build_smask_job<'a>(doc: &'a Document, smask_id: ObjectId) -> Option<SmaskJob<'a>> {
    let stream = doc.get_object(smask_id).ok()?.as_stream().ok()?;
    if stream.dict.get(b"F").is_ok() || stream.dict.get(b"Matte").is_ok() {
        return None;
    }
    if let Ok(cs_obj) = stream.dict.get(b"ColorSpace")
        && !matches!(
            resolve_obj(doc, cs_obj).and_then(|o| o.as_name().ok()),
            Some(b"DeviceGray" | b"G")
        )
    {
        return None;
    }
    let width = stream
        .dict
        .get(b"Width")
        .ok()
        .and_then(|o| resolve_obj(doc, o))
        .and_then(|o| o.as_i64().ok())
        .and_then(|v| u32::try_from(v).ok())?;
    let height = stream
        .dict
        .get(b"Height")
        .ok()
        .and_then(|o| resolve_obj(doc, o))
        .and_then(|o| o.as_i64().ok())
        .and_then(|v| u32::try_from(v).ok())?;
    if width == 0 || height == 0 {
        return None;
    }
    let bpc = stream
        .dict
        .get(b"BitsPerComponent")
        .ok()
        .and_then(|o| resolve_obj(doc, o))
        .and_then(|o| o.as_i64().ok())
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(8);
    if bpc != 8 {
        return None;
    }
    if stream.dict.get(b"Decode").is_ok() {
        return None;
    }

    let filters = extract_filters(doc, &stream.dict)?;
    if !matches!(filters.as_slice(), [] | [PdfFilter::Flate]) {
        return None;
    }
    let flate_parms = extract_flate_parms(doc, &stream.dict, 0);

    Some(SmaskJob {
        id: smask_id,
        width,
        height,
        bpc,
        filters,
        flate_parms,
        orig_len: stream.content.len(),
        raw_content: &stream.content,
    })
}

fn collect_image_jobs<'a>(
    doc: &'a Document,
    display_sizes: &HashMap<ObjectId, (f64, f64)>,
) -> Vec<ImageJob<'a>> {
    let mut smask_counts: HashMap<ObjectId, usize> = HashMap::new();
    let mut mask_ids: HashSet<ObjectId> = HashSet::new();

    for obj in doc.objects.values() {
        let Ok(stream) = obj.as_stream() else {
            continue;
        };
        let is_image = stream
            .dict
            .get(b"Subtype")
            .ok()
            .and_then(|o| resolve_obj(doc, o))
            .and_then(|o| o.as_name().ok())
            == Some(b"Image");
        if !is_image {
            continue;
        }
        if let Ok(smask) = stream.dict.get(b"SMask")
            && let Ok(id) = smask.as_reference()
        {
            *smask_counts.entry(id).or_insert(0) += 1;
        }
        if let Ok(mask) = stream.dict.get(b"Mask")
            && let Ok(id) = mask.as_reference()
        {
            mask_ids.insert(id);
        }
    }

    let mut jobs = Vec::new();
    for (&id, obj) in &doc.objects {
        if smask_counts.contains_key(&id) || mask_ids.contains(&id) {
            continue;
        }
        let Ok(stream) = obj.as_stream() else {
            continue;
        };
        if stream
            .dict
            .get(b"Subtype")
            .ok()
            .and_then(|o| resolve_obj(doc, o))
            .and_then(|o| o.as_name().ok())
            != Some(b"Image")
        {
            continue;
        }
        if stream.dict.get(b"F").is_ok() {
            continue;
        }
        if stream
            .dict
            .get(b"ImageMask")
            .ok()
            .and_then(|o| resolve_obj(doc, o))
            .and_then(|o| o.as_bool().ok())
            == Some(true)
        {
            continue;
        }
        if stream.dict.get(b"Mask").is_ok() || smask_has_matte(doc, &stream.dict) {
            continue;
        }

        let Some(width) = stream
            .dict
            .get(b"Width")
            .ok()
            .and_then(|o| resolve_obj(doc, o))
            .and_then(|o| o.as_i64().ok())
            .and_then(|v| u32::try_from(v).ok())
            .filter(|&v| v > 0)
        else {
            continue;
        };
        let Some(height) = stream
            .dict
            .get(b"Height")
            .ok()
            .and_then(|o| resolve_obj(doc, o))
            .and_then(|o| o.as_i64().ok())
            .and_then(|v| u32::try_from(v).ok())
            .filter(|&v| v > 0)
        else {
            continue;
        };
        let bpc = stream
            .dict
            .get(b"BitsPerComponent")
            .ok()
            .and_then(|o| resolve_obj(doc, o))
            .and_then(|o| o.as_i64().ok())
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(8);
        if bpc != 8 {
            continue;
        }

        let Some(filters) = extract_filters(doc, &stream.dict) else {
            continue;
        };
        let is_dct = matches!(
            filters.as_slice(),
            [PdfFilter::Dct] | [PdfFilter::Flate, PdfFilter::Dct]
        );
        let is_raw_or_flate = matches!(filters.as_slice(), [] | [PdfFilter::Flate]);
        if !is_dct && !is_raw_or_flate {
            continue;
        }

        if matches!(filters.as_slice(), [PdfFilter::Flate, PdfFilter::Dct])
            && extract_flate_parms(doc, &stream.dict, 0).is_some_and(|p| p.predictor != 1)
        {
            continue;
        }

        let Some(cs_obj) = stream.dict.get(b"ColorSpace").ok() else {
            continue;
        };
        let Some((color_space, preserve_color_space)) = parse_color_space(doc, cs_obj) else {
            continue;
        };
        if is_dct && !matches!(color_space, PdfColorSpace::Rgb | PdfColorSpace::Gray) {
            continue;
        }

        if let Some(dct_idx) = filters.iter().position(|f| *f == PdfFilter::Dct)
            && matches!(color_space, PdfColorSpace::Rgb)
            && dct_has_zero_color_transform(doc, &stream.dict, dct_idx)
        {
            continue;
        }

        let decode_channels = match &color_space {
            PdfColorSpace::Gray => 1,
            PdfColorSpace::Rgb => 3,
            PdfColorSpace::Cmyk => 4,
            PdfColorSpace::Indexed { .. } => 1,
        };
        let invert_cmyk = match &color_space {
            PdfColorSpace::Indexed { .. } => {
                if stream.dict.get(b"Decode").is_ok() {
                    continue;
                }
                false
            }
            _ => match check_decode_array(doc, &stream.dict, decode_channels, !is_dct) {
                Some(inv) => inv,
                None => continue,
            },
        };

        let flate_parms = if is_raw_or_flate {
            extract_flate_parms(doc, &stream.dict, 0)
        } else {
            None
        };

        let smask = stream
            .dict
            .get(b"SMask")
            .ok()
            .and_then(|o| o.as_reference().ok())
            .filter(|sid| {
                smask_counts.get(sid).copied() == Some(1) && !display_sizes.contains_key(sid)
            })
            .and_then(|sid| build_smask_job(doc, sid));

        jobs.push(ImageJob {
            id,
            width,
            height,
            bpc,
            color_space,
            preserve_color_space,
            invert_cmyk,
            filters,
            flate_parms,
            orig_len: stream.content.len(),
            raw_content: &stream.content,
            display_pt: display_sizes.get(&id).copied(),
            smask,
        });
    }

    jobs
}

fn format_lopdf_open_error(err: &lopdf::Error, lang: ResolvedLanguage) -> String {
    let lower = err.to_string().to_ascii_lowercase();
    if lower.contains("decrypt") || lower.contains("encrypt") || lower.contains("password") {
        return tr(lang, "PDF защищён паролем", "PDF is password-protected").to_string();
    }
    let prefix = tr(lang, "Не удалось открыть PDF", "Failed to open PDF");
    format!("{prefix}: {err}")
}

pub fn compress_pdf_bytes(
    input: &[u8],
    options: PdfCompressOptions,
    lang: ResolvedLanguage,
) -> Result<PdfCompressOutcome, String> {
    let original_bytes = input.len() as u64;
    let dpi = options.dpi.clamp(36, 600);
    let quality = options.quality.clamp(1, 100);

    let mut doc = Document::load_mem(input).map_err(|e| format_lopdf_open_error(&e, lang))?;
    if doc.is_encrypted() {
        return Err(tr(lang, "PDF защищён паролем", "PDF is password-protected").to_string());
    }

    let updates: Vec<CompressedImage> = {
        let display_sizes = collect_image_display_sizes(&doc);
        let jobs = collect_image_jobs(&doc, &display_sizes);
        jobs.into_par_iter()
            .filter_map(|job| process_image_job(job, dpi, quality))
            .collect()
    };

    let images_optimized = updates.len();
    for upd in updates {
        if let Ok(Object::Stream(stream)) = doc.get_object_mut(upd.id) {
            let new_len = upd.jpeg_bytes.len() as i64;
            stream.content = upd.jpeg_bytes;
            stream.allows_compression = false;
            stream.dict.set("Width", Object::Integer(upd.width as i64));
            stream
                .dict
                .set("Height", Object::Integer(upd.height as i64));
            stream.dict.set("BitsPerComponent", Object::Integer(8));
            if !upd.preserve_color_space {
                stream
                    .dict
                    .set("ColorSpace", Object::Name(upd.cs_name.to_vec()));
                stream.dict.remove(b"Intent");
            }
            stream
                .dict
                .set("Filter", Object::Name(b"DCTDecode".to_vec()));
            stream.dict.set("Length", Object::Integer(new_len));
            stream.dict.remove(b"DecodeParms");
            stream.dict.remove(b"Decode");
            stream.dict.remove(b"ColorTransform");
            stream.dict.remove(b"JBIG2Globals");
        }

        if let Some(smask) = upd.updated_smask
            && let Ok(Object::Stream(stream)) = doc.get_object_mut(smask.id)
        {
            let new_len = smask.flate_bytes.len() as i64;
            stream.content = smask.flate_bytes;
            stream.allows_compression = false;
            stream
                .dict
                .set("Width", Object::Integer(smask.width as i64));
            stream
                .dict
                .set("Height", Object::Integer(smask.height as i64));
            stream.dict.set("BitsPerComponent", Object::Integer(8));
            stream
                .dict
                .set("ColorSpace", Object::Name(b"DeviceGray".to_vec()));
            stream
                .dict
                .set("Filter", Object::Name(b"FlateDecode".to_vec()));
            stream.dict.set("Length", Object::Integer(new_len));
            stream.dict.remove(b"DecodeParms");
            stream.dict.remove(b"Decode");
        }
    }

    doc.compress();

    let mut out_bytes = Vec::new();
    doc.save_to(&mut out_bytes).map_err(|e| {
        let prefix = tr(lang, "Не удалось сохранить PDF", "Failed to save PDF");
        format!("{prefix}: {e}")
    })?;

    let compressed_bytes = out_bytes.len() as u64;
    if compressed_bytes >= original_bytes {
        return Ok(PdfCompressOutcome::NotSmaller {
            original_bytes,
            candidate_bytes: compressed_bytes,
        });
    }

    Ok(PdfCompressOutcome::Compressed {
        bytes: out_bytes,
        original_bytes,
        compressed_bytes,
        images_optimized,
    })
}

pub fn compress_pdf_file_to_bytes(
    file_path: &Path,
    options: PdfCompressOptions,
    lang: ResolvedLanguage,
) -> Result<PdfCompressOutcome, String> {
    let bytes = fs::read(to_fs_path(file_path)).map_err(|e| {
        let prefix = tr(lang, "Не удалось прочитать PDF", "Failed to read PDF");
        format!("{prefix}: {e}")
    })?;
    compress_pdf_bytes(&bytes, options, lang)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use lopdf::Stream;

    fn flate_compress(data: &[u8]) -> Vec<u8> {
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(data).unwrap();
        enc.finish().unwrap()
    }

    fn make_noisy_rgb_bytes(w: u32, h: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity((w * h * 3) as usize);
        let mut state = 0x1234_5678u32;
        for y in 0..h {
            for x in 0..w {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = ((state >> 24) as u8) & 0x1F;
                let r = ((x * 255 / w.max(1)) as u8).saturating_add(noise);
                let g = ((y * 255 / h.max(1)) as u8).saturating_add(noise);
                let b = (((x + y) * 127 / (w + h).max(1)) as u8).saturating_add(noise);
                out.push(r);
                out.push(g);
                out.push(b);
            }
        }
        out
    }

    fn make_noisy_gray_bytes(w: u32, h: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity((w * h) as usize);
        let mut state = 0x8765_4321u32;
        for y in 0..h {
            for x in 0..w {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = ((state >> 24) as u8) & 0x1F;
                out.push((((x ^ y) & 0xFF) as u8).wrapping_add(noise));
            }
        }
        out
    }

    fn build_single_page_pdf<F>(
        content_stream: &[u8],
        precompress: bool,
        add_xobjects: F,
    ) -> Vec<u8>
    where
        F: FnOnce(&mut Document) -> Vec<(&'static str, ObjectId)>,
    {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();

        let mut font_dict = Dictionary::new();
        font_dict.set("Type", Object::Name(b"Font".to_vec()));
        font_dict.set("Subtype", Object::Name(b"Type1".to_vec()));
        font_dict.set("BaseFont", Object::Name(b"Helvetica".to_vec()));
        let font_id = doc.add_object(Object::Dictionary(font_dict));

        let xobjects = add_xobjects(&mut doc);

        let mut xobj_dict = Dictionary::new();
        for (name, id) in xobjects {
            xobj_dict.set(name, Object::Reference(id));
        }

        let mut fonts_dict = Dictionary::new();
        fonts_dict.set("F1", Object::Reference(font_id));

        let mut resources = Dictionary::new();
        resources.set("Font", Object::Dictionary(fonts_dict));
        if !xobj_dict.is_empty() {
            resources.set("XObject", Object::Dictionary(xobj_dict));
        }

        let content_id = doc.add_object(Object::Stream(Stream::new(
            Dictionary::new(),
            content_stream.to_vec(),
        )));

        let mut page_dict = Dictionary::new();
        page_dict.set("Type", Object::Name(b"Page".to_vec()));
        page_dict.set("Parent", Object::Reference(pages_id));
        page_dict.set(
            "MediaBox",
            Object::Array(vec![0.into(), 0.into(), 595.into(), 842.into()]),
        );
        page_dict.set("Resources", Object::Dictionary(resources));
        page_dict.set("Contents", Object::Reference(content_id));
        let page_id = doc.add_object(Object::Dictionary(page_dict));

        let mut pages_dict = Dictionary::new();
        pages_dict.set("Type", Object::Name(b"Pages".to_vec()));
        pages_dict.set("Kids", Object::Array(vec![Object::Reference(page_id)]));
        pages_dict.set("Count", Object::Integer(1));
        doc.objects.insert(pages_id, Object::Dictionary(pages_dict));

        let mut catalog = Dictionary::new();
        catalog.set("Type", Object::Name(b"Catalog".to_vec()));
        catalog.set("Pages", Object::Reference(pages_id));
        let catalog_id = doc.add_object(Object::Dictionary(catalog));
        doc.trailer.set("Root", Object::Reference(catalog_id));

        if precompress {
            doc.compress();
        }

        let mut out = Vec::new();
        doc.save_to(&mut out).unwrap();
        out
    }

    #[test]
    fn format_compressed_stem_matches_pattern() {
        assert_eq!(format_compressed_stem("Отчёт", 144, 75), "Отчёт_144_75");
        assert_eq!(format_compressed_stem("scan", 96, 60), "scan_96_60");
    }

    #[test]
    fn unfilter_png_predictors_all_five_modes() {
        let row0 = [10u8, 20, 30, 40, 50, 60];
        let row1 = [15u8, 25, 35, 45, 55, 65];
        let bpp = 3usize;
        let row_bytes = 6usize;

        let mut encoded = Vec::new();
        encoded.push(0);
        encoded.extend_from_slice(&row0);
        encoded.push(1);
        for x in 0..row_bytes {
            let left = if x >= bpp { row1[x - bpp] } else { 0 };
            encoded.push(row1[x].wrapping_sub(left));
        }
        let decoded = unfilter_png(&encoded, 2, row_bytes, bpp).unwrap();
        assert_eq!(&decoded[..6], &row0);
        assert_eq!(&decoded[6..12], &row1);

        let mut encoded_up = Vec::new();
        encoded_up.push(0);
        encoded_up.extend_from_slice(&row0);
        encoded_up.push(2);
        for x in 0..row_bytes {
            encoded_up.push(row1[x].wrapping_sub(row0[x]));
        }
        let decoded_up = unfilter_png(&encoded_up, 2, row_bytes, bpp).unwrap();
        assert_eq!(&decoded_up[6..12], &row1);

        let mut encoded_avg = Vec::new();
        encoded_avg.push(0);
        encoded_avg.extend_from_slice(&row0);
        encoded_avg.push(3);
        for x in 0..row_bytes {
            let left = if x >= bpp { row1[x - bpp] } else { 0 };
            let avg = ((left as u16 + row0[x] as u16) / 2) as u8;
            encoded_avg.push(row1[x].wrapping_sub(avg));
        }
        let decoded_avg = unfilter_png(&encoded_avg, 2, row_bytes, bpp).unwrap();
        assert_eq!(&decoded_avg[6..12], &row1);

        let mut encoded_paeth = Vec::new();
        encoded_paeth.push(0);
        encoded_paeth.extend_from_slice(&row0);
        encoded_paeth.push(4);
        for x in 0..row_bytes {
            let left = if x >= bpp { row1[x - bpp] } else { 0 };
            let up = row0[x];
            let up_left = if x >= bpp { row0[x - bpp] } else { 0 };
            encoded_paeth.push(row1[x].wrapping_sub(paeth_predictor(left, up, up_left)));
        }
        let decoded_paeth = unfilter_png(&encoded_paeth, 2, row_bytes, bpp).unwrap();
        assert_eq!(&decoded_paeth[6..12], &row1);
    }

    #[test]
    fn unfilter_tiff_predictor_restores_deltas() {
        let orig = [10u8, 20, 30, 15, 25, 40];
        let encoded = [10u8, 20, 30, 5, 5, 10];
        let decoded = unfilter_tiff_8(&encoded, 1, 6, 3).unwrap();
        assert_eq!(decoded, orig);
    }

    #[test]
    fn decode_flate_pixels_supports_omitted_colors_and_rejects_row_mismatch() {
        let row0 = [10u8, 20, 30, 40, 50, 60];
        let mut png_bytes = Vec::new();
        png_bytes.push(0);
        png_bytes.extend_from_slice(&row0);
        let compressed = flate_compress(&png_bytes);

        let parms_byte_cols = FlateParms {
            predictor: 12,
            colors: None,
            bpc: 8,
            columns: Some(6),
        };
        let decoded = decode_flate_pixels(&compressed, Some(parms_byte_cols), 2, 1, 3, 8).unwrap();
        assert_eq!(decoded, row0);

        let parms_mismatch = FlateParms {
            predictor: 12,
            colors: Some(1),
            bpc: 8,
            columns: Some(8),
        };
        assert!(decode_flate_pixels(&compressed, Some(parms_mismatch), 2, 1, 3, 8).is_none());
    }

    #[test]
    fn walk_content_stream_handles_deep_q_nesting_without_ctm_drift() {
        let flate_rgb = flate_compress(&make_noisy_rgb_bytes(4, 4));
        let mut img_dict = Dictionary::new();
        img_dict.set("Type", Object::Name(b"XObject".to_vec()));
        img_dict.set("Subtype", Object::Name(b"Image".to_vec()));
        img_dict.set("Width", Object::Integer(4));
        img_dict.set("Height", Object::Integer(4));
        img_dict.set("ColorSpace", Object::Name(b"DeviceRGB".to_vec()));
        img_dict.set("BitsPerComponent", Object::Integer(8));
        img_dict.set("Filter", Object::Name(b"FlateDecode".to_vec()));
        img_dict.set("Length", Object::Integer(flate_rgb.len() as i64));
        let mut img_stream = Stream::new(img_dict, flate_rgb);
        img_stream.allows_compression = false;

        let mut content = String::from("q 0.5 0 0 0.5 0 0 cm ");
        for _ in 0..(MAX_STATE_STACK + 20) {
            content.push_str("q ");
        }
        content.push_str("4 0 0 4 0 0 cm ");
        for _ in 0..(MAX_STATE_STACK + 20) {
            content.push_str("Q ");
        }
        content.push_str("288 0 0 288 0 0 cm /Im0 Do Q");

        let mut img_id: ObjectId = (0, 0);
        let pdf_bytes = build_single_page_pdf(content.as_bytes(), false, |doc| {
            img_id = doc.add_object(Object::Stream(img_stream));
            vec![("Im0", img_id)]
        });

        let doc = Document::load_mem(&pdf_bytes).unwrap();
        let sizes = collect_image_display_sizes(&doc);
        let (w_pt, h_pt) = sizes.get(&img_id).copied().expect("image display size");
        assert!((w_pt - 144.0).abs() < 1e-3);
        assert!((h_pt - 144.0).abs() < 1e-3);
    }

    #[test]
    fn compress_pdf_shrinks_high_res_image_and_preserves_text() {
        let raw_rgb = make_noisy_rgb_bytes(600, 600);
        let flate_rgb = flate_compress(&raw_rgb);

        let mut img_dict = Dictionary::new();
        img_dict.set("Type", Object::Name(b"XObject".to_vec()));
        img_dict.set("Subtype", Object::Name(b"Image".to_vec()));
        img_dict.set("Width", Object::Integer(600));
        img_dict.set("Height", Object::Integer(600));
        img_dict.set("ColorSpace", Object::Name(b"DeviceRGB".to_vec()));
        img_dict.set("BitsPerComponent", Object::Integer(8));
        img_dict.set("Filter", Object::Name(b"FlateDecode".to_vec()));
        img_dict.set("Length", Object::Integer(flate_rgb.len() as i64));

        let mut img_stream = Stream::new(img_dict, flate_rgb);
        img_stream.allows_compression = false;

        let content =
            b"q 144 0 0 144 72 400 cm /Im0 Do Q BT /F1 12 Tf 72 720 Td (Hello Selectable Text) Tj ET";
        let mut img_id: ObjectId = (0, 0);
        let input_pdf = build_single_page_pdf(content, true, |doc| {
            img_id = doc.add_object(Object::Stream(img_stream));
            vec![("Im0", img_id)]
        });

        let outcome = compress_pdf_bytes(
            &input_pdf,
            PdfCompressOptions {
                dpi: 144,
                quality: 75,
            },
            ResolvedLanguage::En,
        )
        .unwrap();

        let PdfCompressOutcome::Compressed {
            bytes,
            original_bytes,
            compressed_bytes,
            images_optimized,
        } = outcome
        else {
            panic!("expected PDF to compress significantly");
        };

        assert_eq!(images_optimized, 1);
        assert!(compressed_bytes * 2 < original_bytes);

        let reloaded = Document::load_mem(&bytes).unwrap();
        let page_id = *reloaded.get_pages().values().next().unwrap();
        let page_content = reloaded.get_page_content(page_id);
        let content_str = String::from_utf8_lossy(&page_content);
        assert!(content_str.contains("Hello Selectable Text"));

        let updated_img = reloaded.get_object(img_id).unwrap().as_stream().unwrap();
        assert_eq!(
            updated_img.dict.get(b"Filter").unwrap().as_name().unwrap(),
            b"DCTDecode"
        );
        assert_eq!(
            updated_img.dict.get(b"Width").unwrap().as_i64().unwrap(),
            288
        );
        assert_eq!(
            updated_img.dict.get(b"Height").unwrap().as_i64().unwrap(),
            288
        );
    }

    #[test]
    fn compress_pdf_resizes_smask_alongside_base_image() {
        let flate_rgb = flate_compress(&make_noisy_rgb_bytes(600, 600));
        let flate_alpha = flate_compress(&make_noisy_gray_bytes(600, 600));

        let mut smask_dict = Dictionary::new();
        smask_dict.set("Type", Object::Name(b"XObject".to_vec()));
        smask_dict.set("Subtype", Object::Name(b"Image".to_vec()));
        smask_dict.set("Width", Object::Integer(600));
        smask_dict.set("Height", Object::Integer(600));
        smask_dict.set("ColorSpace", Object::Name(b"DeviceGray".to_vec()));
        smask_dict.set("BitsPerComponent", Object::Integer(8));
        smask_dict.set("Filter", Object::Name(b"FlateDecode".to_vec()));
        smask_dict.set("Length", Object::Integer(flate_alpha.len() as i64));
        let mut smask_stream = Stream::new(smask_dict, flate_alpha);
        smask_stream.allows_compression = false;

        let content = b"q 144 0 0 144 72 400 cm /Im0 Do Q";
        let mut smask_id: ObjectId = (0, 0);
        let input_pdf = build_single_page_pdf(content, true, |doc| {
            smask_id = doc.add_object(Object::Stream(smask_stream));

            let mut img_dict = Dictionary::new();
            img_dict.set("Type", Object::Name(b"XObject".to_vec()));
            img_dict.set("Subtype", Object::Name(b"Image".to_vec()));
            img_dict.set("Width", Object::Integer(600));
            img_dict.set("Height", Object::Integer(600));
            img_dict.set("ColorSpace", Object::Name(b"DeviceRGB".to_vec()));
            img_dict.set("BitsPerComponent", Object::Integer(8));
            img_dict.set("Filter", Object::Name(b"FlateDecode".to_vec()));
            img_dict.set("SMask", Object::Reference(smask_id));
            img_dict.set("Length", Object::Integer(flate_rgb.len() as i64));
            let mut img_stream = Stream::new(img_dict, flate_rgb);
            img_stream.allows_compression = false;

            let img_id = doc.add_object(Object::Stream(img_stream));
            vec![("Im0", img_id)]
        });

        let PdfCompressOutcome::Compressed { bytes, .. } = compress_pdf_bytes(
            &input_pdf,
            PdfCompressOptions {
                dpi: 144,
                quality: 75,
            },
            ResolvedLanguage::En,
        )
        .unwrap()
        else {
            panic!("expected PDF with SMask to compress");
        };

        let reloaded = Document::load_mem(&bytes).unwrap();
        let smask_obj = reloaded.get_object(smask_id).unwrap().as_stream().unwrap();
        assert_eq!(
            smask_obj.dict.get(b"Filter").unwrap().as_name().unwrap(),
            b"FlateDecode"
        );
        assert_eq!(
            smask_obj
                .dict
                .get(b"ColorSpace")
                .unwrap()
                .as_name()
                .unwrap(),
            b"DeviceGray"
        );
        assert_eq!(smask_obj.dict.get(b"Width").unwrap().as_i64().unwrap(), 288);
        assert_eq!(
            smask_obj.dict.get(b"Height").unwrap().as_i64().unwrap(),
            288
        );
    }

    #[test]
    fn compress_pdf_skips_smask_with_matte_and_dct_zero_color_transform() {
        let flate_rgb = flate_compress(&make_noisy_rgb_bytes(600, 600));
        let flate_alpha = flate_compress(&make_noisy_gray_bytes(600, 600));

        let mut smask_dict = Dictionary::new();
        smask_dict.set("Type", Object::Name(b"XObject".to_vec()));
        smask_dict.set("Subtype", Object::Name(b"Image".to_vec()));
        smask_dict.set("Width", Object::Integer(600));
        smask_dict.set("Height", Object::Integer(600));
        smask_dict.set("ColorSpace", Object::Name(b"DeviceGray".to_vec()));
        smask_dict.set("BitsPerComponent", Object::Integer(8));
        smask_dict.set("Filter", Object::Name(b"FlateDecode".to_vec()));
        smask_dict.set("Matte", Object::Array(vec![1.into(), 1.into(), 1.into()]));
        smask_dict.set("Length", Object::Integer(flate_alpha.len() as i64));
        let mut smask_stream = Stream::new(smask_dict, flate_alpha);
        smask_stream.allows_compression = false;

        let rgb_img = RgbImage::from_raw(600, 600, make_noisy_rgb_bytes(600, 600)).unwrap();
        let mut jpeg_bytes = Vec::new();
        rgb_img
            .write_with_encoder(JpegEncoder::new_with_quality(&mut jpeg_bytes, 95))
            .unwrap();
        let mut dct_parms = Dictionary::new();
        dct_parms.set("ColorTransform", Object::Integer(0));
        let mut dct_dict = Dictionary::new();
        dct_dict.set("Type", Object::Name(b"XObject".to_vec()));
        dct_dict.set("Subtype", Object::Name(b"Image".to_vec()));
        dct_dict.set("Width", Object::Integer(600));
        dct_dict.set("Height", Object::Integer(600));
        dct_dict.set("ColorSpace", Object::Name(b"DeviceRGB".to_vec()));
        dct_dict.set("BitsPerComponent", Object::Integer(8));
        dct_dict.set("Filter", Object::Name(b"DCTDecode".to_vec()));
        dct_dict.set("DecodeParms", Object::Dictionary(dct_parms));
        dct_dict.set("Length", Object::Integer(jpeg_bytes.len() as i64));
        let mut dct_stream = Stream::new(dct_dict, jpeg_bytes);
        dct_stream.allows_compression = false;

        let pdf = build_single_page_pdf(
            b"q 144 0 0 144 10 10 cm /Im0 Do Q q 144 0 0 144 200 10 cm /Im1 Do Q",
            true,
            |doc| {
                let smask_id = doc.add_object(Object::Stream(smask_stream));
                let mut matte_img_dict = Dictionary::new();
                matte_img_dict.set("Type", Object::Name(b"XObject".to_vec()));
                matte_img_dict.set("Subtype", Object::Name(b"Image".to_vec()));
                matte_img_dict.set("Width", Object::Integer(600));
                matte_img_dict.set("Height", Object::Integer(600));
                matte_img_dict.set("ColorSpace", Object::Name(b"DeviceRGB".to_vec()));
                matte_img_dict.set("BitsPerComponent", Object::Integer(8));
                matte_img_dict.set("Filter", Object::Name(b"FlateDecode".to_vec()));
                matte_img_dict.set("SMask", Object::Reference(smask_id));
                matte_img_dict.set("Length", Object::Integer(flate_rgb.len() as i64));
                let mut matte_img_stream = Stream::new(matte_img_dict, flate_rgb);
                matte_img_stream.allows_compression = false;

                let id0 = doc.add_object(Object::Stream(matte_img_stream));
                let id1 = doc.add_object(Object::Stream(dct_stream));
                vec![("Im0", id0), ("Im1", id1)]
            },
        );

        let res = compress_pdf_bytes(
            &pdf,
            PdfCompressOptions {
                dpi: 144,
                quality: 75,
            },
            ResolvedLanguage::En,
        )
        .unwrap();
        assert!(matches!(res, PdfCompressOutcome::NotSmaller { .. }));
    }

    #[test]
    fn compress_pdf_returns_not_smaller_for_text_only_and_protected_images() {
        let text_only = build_single_page_pdf(
            b"BT /F1 12 Tf 72 720 Td (Pure vector text) Tj ET",
            true,
            |_| Vec::new(),
        );
        let res = compress_pdf_bytes(
            &text_only,
            PdfCompressOptions {
                dpi: 144,
                quality: 75,
            },
            ResolvedLanguage::En,
        )
        .unwrap();
        assert!(matches!(res, PdfCompressOutcome::NotSmaller { .. }));

        let mut mono_dict = Dictionary::new();
        mono_dict.set("Type", Object::Name(b"XObject".to_vec()));
        mono_dict.set("Subtype", Object::Name(b"Image".to_vec()));
        mono_dict.set("Width", Object::Integer(64));
        mono_dict.set("Height", Object::Integer(64));
        mono_dict.set("ColorSpace", Object::Name(b"DeviceGray".to_vec()));
        mono_dict.set("BitsPerComponent", Object::Integer(1));
        let mono_bytes = flate_compress(&vec![0xAA; 64 * 8]);
        mono_dict.set("Filter", Object::Name(b"FlateDecode".to_vec()));
        mono_dict.set("Length", Object::Integer(mono_bytes.len() as i64));
        let mut mono_stream = Stream::new(mono_dict, mono_bytes);
        mono_stream.allows_compression = false;

        let masked_bytes = flate_compress(&make_noisy_rgb_bytes(100, 100));
        let mut masked_dict = Dictionary::new();
        masked_dict.set("Type", Object::Name(b"XObject".to_vec()));
        masked_dict.set("Subtype", Object::Name(b"Image".to_vec()));
        masked_dict.set("Width", Object::Integer(100));
        masked_dict.set("Height", Object::Integer(100));
        masked_dict.set("ColorSpace", Object::Name(b"DeviceRGB".to_vec()));
        masked_dict.set("BitsPerComponent", Object::Integer(8));
        masked_dict.set(
            "Mask",
            Object::Array(vec![
                255.into(),
                255.into(),
                255.into(),
                255.into(),
                255.into(),
                255.into(),
            ]),
        );
        masked_dict.set("Filter", Object::Name(b"FlateDecode".to_vec()));
        masked_dict.set("Length", Object::Integer(masked_bytes.len() as i64));
        let mut masked_stream = Stream::new(masked_dict, masked_bytes);
        masked_stream.allows_compression = false;

        let protected_pdf = build_single_page_pdf(
            b"q 72 0 0 72 10 10 cm /Im0 Do Q q 72 0 0 72 90 10 cm /Im1 Do Q",
            true,
            |doc| {
                let mono_id = doc.add_object(Object::Stream(mono_stream));
                let masked_id = doc.add_object(Object::Stream(masked_stream));
                vec![("Im0", mono_id), ("Im1", masked_id)]
            },
        );
        let res_protected = compress_pdf_bytes(
            &protected_pdf,
            PdfCompressOptions {
                dpi: 144,
                quality: 75,
            },
            ResolvedLanguage::En,
        )
        .unwrap();
        assert!(matches!(
            res_protected,
            PdfCompressOutcome::NotSmaller { .. }
        ));
    }

    #[test]
    fn decode_flate_pixels_uses_spec_default_colors_one_for_rgb_stream() {
        let raw = [10u8, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120];
        let mut png_bytes = Vec::new();
        for row in raw.chunks_exact(2) {
            png_bytes.push(0);
            png_bytes.extend_from_slice(row);
        }
        let compressed = flate_compress(&png_bytes);

        let parms = FlateParms {
            predictor: 12,
            colors: None,
            bpc: 8,
            columns: Some(2),
        };
        let decoded = decode_flate_pixels(&compressed, Some(parms), 2, 2, 3, 8).unwrap();
        assert_eq!(decoded, raw);
    }

    #[test]
    fn compress_pdf_preserves_icc_rgb_and_skips_non_unit_icc_range() {
        let flate_rgb = flate_compress(&make_noisy_rgb_bytes(600, 600));
        let flate_lab = flate_compress(&make_noisy_rgb_bytes(600, 600));

        let mut icc_rgb_id: ObjectId = (0, 0);
        let mut img_rgb_id: ObjectId = (0, 0);
        let mut img_lab_id: ObjectId = (0, 0);

        let pdf = build_single_page_pdf(
            b"q 144 0 0 144 10 10 cm /Im0 Do Q q 144 0 0 144 200 10 cm /Im1 Do Q",
            true,
            |doc| {
                let mut icc_rgb_dict = Dictionary::new();
                icc_rgb_dict.set("N", Object::Integer(3));
                icc_rgb_id = doc.add_object(Object::Stream(Stream::new(icc_rgb_dict, vec![0; 16])));

                let mut icc_lab_dict = Dictionary::new();
                icc_lab_dict.set("N", Object::Integer(3));
                icc_lab_dict.set(
                    "Range",
                    Object::Array(vec![
                        0.into(),
                        100.into(),
                        (-128).into(),
                        127.into(),
                        (-128).into(),
                        127.into(),
                    ]),
                );
                let icc_lab_id =
                    doc.add_object(Object::Stream(Stream::new(icc_lab_dict, vec![0; 16])));

                let mut d0 = Dictionary::new();
                d0.set("Type", Object::Name(b"XObject".to_vec()));
                d0.set("Subtype", Object::Name(b"Image".to_vec()));
                d0.set("Width", Object::Integer(600));
                d0.set("Height", Object::Integer(600));
                d0.set(
                    "ColorSpace",
                    Object::Array(vec![
                        Object::Name(b"ICCBased".to_vec()),
                        Object::Reference(icc_rgb_id),
                    ]),
                );
                d0.set("BitsPerComponent", Object::Integer(8));
                d0.set("Filter", Object::Name(b"FlateDecode".to_vec()));
                d0.set("Length", Object::Integer(flate_rgb.len() as i64));
                let mut s0 = Stream::new(d0, flate_rgb);
                s0.allows_compression = false;
                img_rgb_id = doc.add_object(Object::Stream(s0));

                let mut d1 = Dictionary::new();
                d1.set("Type", Object::Name(b"XObject".to_vec()));
                d1.set("Subtype", Object::Name(b"Image".to_vec()));
                d1.set("Width", Object::Integer(600));
                d1.set("Height", Object::Integer(600));
                d1.set(
                    "ColorSpace",
                    Object::Array(vec![
                        Object::Name(b"ICCBased".to_vec()),
                        Object::Reference(icc_lab_id),
                    ]),
                );
                d1.set("BitsPerComponent", Object::Integer(8));
                d1.set("Filter", Object::Name(b"FlateDecode".to_vec()));
                d1.set("Length", Object::Integer(flate_lab.len() as i64));
                let mut s1 = Stream::new(d1, flate_lab);
                s1.allows_compression = false;
                img_lab_id = doc.add_object(Object::Stream(s1));

                vec![("Im0", img_rgb_id), ("Im1", img_lab_id)]
            },
        );

        let PdfCompressOutcome::Compressed {
            bytes,
            images_optimized,
            ..
        } = compress_pdf_bytes(
            &pdf,
            PdfCompressOptions {
                dpi: 144,
                quality: 75,
            },
            ResolvedLanguage::En,
        )
        .unwrap()
        else {
            panic!("expected ICC RGB image to compress");
        };

        assert_eq!(images_optimized, 1);
        let reloaded = Document::load_mem(&bytes).unwrap();

        let rgb_stream = reloaded.get_object(img_rgb_id).unwrap().as_stream().unwrap();
        assert_eq!(
            rgb_stream.dict.get(b"Filter").unwrap().as_name().unwrap(),
            b"DCTDecode"
        );
        let cs_arr = rgb_stream.dict.get(b"ColorSpace").unwrap().as_array().unwrap();
        assert_eq!(cs_arr[0].as_name().unwrap(), b"ICCBased");
        assert_eq!(cs_arr[1].as_reference().unwrap(), icc_rgb_id);

        let lab_stream = reloaded.get_object(img_lab_id).unwrap().as_stream().unwrap();
        assert_eq!(
            lab_stream.dict.get(b"Filter").unwrap().as_name().unwrap(),
            b"FlateDecode"
        );
    }

    pub(crate) fn sample_compressible_pdf() -> Vec<u8> {
        let flate_rgb = flate_compress(&make_noisy_rgb_bytes(600, 600));
        let mut img_dict = Dictionary::new();
        img_dict.set("Type", Object::Name(b"XObject".to_vec()));
        img_dict.set("Subtype", Object::Name(b"Image".to_vec()));
        img_dict.set("Width", Object::Integer(600));
        img_dict.set("Height", Object::Integer(600));
        img_dict.set("ColorSpace", Object::Name(b"DeviceRGB".to_vec()));
        img_dict.set("BitsPerComponent", Object::Integer(8));
        img_dict.set("Filter", Object::Name(b"FlateDecode".to_vec()));
        img_dict.set("Length", Object::Integer(flate_rgb.len() as i64));
        let mut img_stream = Stream::new(img_dict, flate_rgb);
        img_stream.allows_compression = false;

        let content =
            b"q 144 0 0 144 72 400 cm /Im0 Do Q BT /F1 12 Tf 72 720 Td (Sample Text) Tj ET";
        build_single_page_pdf(content, true, |doc| {
            let img_id = doc.add_object(Object::Stream(img_stream));
            vec![("Im0", img_id)]
        })
    }

    pub(crate) fn sample_text_only_pdf() -> Vec<u8> {
        build_single_page_pdf(
            b"BT /F1 12 Tf 72 720 Td (Pure vector text) Tj ET",
            true,
            |_| Vec::new(),
        )
    }
}