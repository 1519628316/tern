//! MP4 AVC samples use sized NAL units. Android's decoder expects start codes,
//! including on each parameter set in the two codec initialization buffers.

use std::mem::MaybeUninit;

const START: [u8; 4] = [0, 0, 0, 1];

pub(super) const YUV_420_888: i32 = 35;
pub(super) const YV12: i32 = i32::from_le_bytes(*b"YV12");
pub(super) const MAX_RECOVERY_PACKETS: usize = 32;
pub(super) const MAX_RECOVERY_BYTES: usize = 8 << 20;

pub(super) struct Initial {
	samples: Option<Vec<(Vec<u8>, u64)>>,
	bytes:   usize,
}

impl Initial {
	pub(super) fn new() -> Self {
		Self { samples: Some(Vec::new()), bytes: 0 }
	}

	pub(super) fn push(&mut self, data: &[u8], pts: u64) {
		let bytes = self.bytes.saturating_add(data.len());
		let overflow = match &self.samples {
			Some(samples) => samples.len() >= MAX_RECOVERY_PACKETS || bytes > MAX_RECOVERY_BYTES,
			None => return,
		};
		if overflow {
			self.disable();
			return;
		}
		if let Some(samples) = &mut self.samples {
			samples.push((data.to_vec(), pts));
		}
		self.bytes = bytes;
	}

	pub(super) fn clear_on_reset(&mut self) {
		if let Some(samples) = &mut self.samples {
			samples.clear();
		}
		self.bytes = 0;
	}

	pub(super) fn samples(&self) -> Option<&[(Vec<u8>, u64)]> {
		self.samples.as_deref()
	}

	pub(super) fn is_active(&self) -> bool {
		self.samples.is_some()
	}

	pub(super) fn take(&mut self) -> Option<Vec<(Vec<u8>, u64)>> {
		self.bytes = 0;
		self.samples.take()
	}

	pub(super) fn disable(&mut self) {
		self.samples = None;
		self.bytes = 0;
	}
}

pub(super) fn plane_span(
	data: *const u8,
	len: i32,
	row: i32,
	pixel: i32,
	(left, top): (usize, usize),
	(width, height): (usize, usize),
) -> Option<std::ops::Range<usize>> {
	if data.is_null() || len <= 0 || row <= 0 || pixel <= 0 {
		return None;
	}
	let row = row as usize;
	let pixel = pixel as usize;
	let x = left.checked_mul(pixel)?;
	let bytes = width.checked_sub(1)?.checked_mul(pixel)?.checked_add(1)?;
	if x.checked_add(bytes)? > row {
		return None;
	}
	let start = top.checked_mul(row)?.checked_add(x)?;
	let end = start
		.checked_add(height.checked_sub(1)?.checked_mul(row)?)?
		.checked_add(bytes)?;
	(end <= len as usize && (data as usize).checked_add(end).is_some()).then_some(start..end)
}

pub(super) fn yuv420_geometry(
	format: i32,
	planes: i32,
	(left, top, right, bottom): (i32, i32, i32, i32),
	y_pixel: i32,
	u_pixel: i32,
	v_pixel: i32,
) -> Option<(u32, u32, usize)> {
	if !matches!(format, YUV_420_888 | YV12)
		|| planes != 3
		|| left < 0
		|| top < 0
		|| right <= left
		|| bottom <= top
		|| y_pixel != 1
		|| !matches!(u_pixel, 1 | 2)
		|| u_pixel != v_pixel
		|| (format == YV12 && u_pixel != 1)
	{
		return None;
	}
	Some(((right - left) as u32, (bottom - top) as u32, u_pixel as usize))
}

pub(super) struct Config {
	pub length_size: usize,
	pub sps:         Vec<u8>,
	pub pps:         Vec<u8>,
}

fn unit<'a>(data: &mut &'a [u8], length_size: usize) -> Option<&'a [u8]> {
	let (size, payload) = data.split_at_checked(length_size)?;
	let len = size.iter().fold(0usize, |n, &b| (n << 8) | usize::from(b));
	let (nal, rest) = payload.split_at_checked(len)?;
	*data = rest;
	(!nal.is_empty()).then_some(nal)
}

pub(super) fn is_idr(mut data: &[u8], length_size: usize) -> bool {
	while let Some(nal) = unit(&mut data, length_size) {
		if nal[0] & 0x1f == 5 {
			return true;
		}
	}
	false
}

fn parameter_sets(data: &mut &[u8], count: u8) -> Option<Vec<u8>> {
	let mut out = Vec::new();
	for _ in 0..count {
		out.extend_from_slice(&START);
		out.extend_from_slice(unit(data, 2)?);
	}
	Some(out)
}

impl Config {
	pub fn parse(data: &[u8]) -> Option<Self> {
		let [1, _, _, _, lengths, sequences, rest @ ..] = data else {
			return None;
		};
		let length_size = usize::from(lengths & 3) + 1;
		let mut data = rest;
		let sps = parameter_sets(&mut data, sequences & 31)?;
		let (&pictures, mut data) = data.split_first()?;
		let pps = parameter_sets(&mut data, pictures)?;
		Some(Self { length_size, sps, pps })
	}
}

/// Write directly into a dequeued codec buffer, without a frame-sized
/// temporary.
pub(super) fn write_sample(
	mut data: &[u8],
	length_size: usize,
	out: &mut [MaybeUninit<u8>],
) -> Option<usize> {
	let mut written = 0;
	while !data.is_empty() {
		let nal = unit(&mut data, length_size)?;
		for bytes in [&START[..], nal] {
			let (dst, _) = out[written..].split_at_mut_checked(bytes.len())?;
			dst.write_copy_of_slice(bytes);
			written += bytes.len();
		}
	}
	Some(written)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn avc_converts_parameter_sets_and_multiple_short_prefixed_units() {
		let config = Config::parse(&[1, 100, 0, 31, 0xfd, 0xe1, 0, 2, 103, 1, 1, 0, 1, 104]).unwrap();
		assert_eq!(config.sps, [0, 0, 0, 1, 103, 1]);
		assert_eq!(config.pps, [0, 0, 0, 1, 104]);
		let mut dst = [MaybeUninit::uninit(); 11];
		let packet = [0, 1, 6, 0, 2, 101, 42];
		assert_eq!(write_sample(&packet, config.length_size, &mut dst), Some(11));
		// SAFETY: the conversion just initialized all eleven bytes.
		let bytes = dst.map(|b| unsafe { b.assume_init() });
		assert_eq!(bytes, [0, 0, 0, 1, 6, 0, 0, 0, 1, 101, 42]);
		assert!(write_sample(&packet[..6], config.length_size, &mut dst).is_none());
		assert!(write_sample(&packet, config.length_size, &mut dst[..10]).is_none());
	}

	#[test]
	fn android_interleaved_chroma_reads_only_the_requested_component() {
		let y = [128; 4];
		let uv = [16, 240, 240, 16];
		let convert = super::super::yuv420_8bit_to_rgba8;
		let image = convert(4, 1, 2, true, false, &y, 4, &uv, 4, &uv[1..], 4).unwrap();
		assert!(image[0] > image[2]);
		assert!(image[8] < image[10]);
	}

	#[test]
	fn android_rejects_unreadable_planes_before_borrowing() {
		let data = [0u8; 15];
		let span = |ptr, len, row| plane_span(ptr, len, row, 2, (1, 0), (3, 2));
		assert_eq!(span(data.as_ptr(), 15, 8), Some(2..15));
		assert_eq!(span(std::ptr::null(), 15, 8), None);
		for len in [-1, 0, 14] {
			assert_eq!(span(data.as_ptr(), len, 8), None);
		}
		for row in [-1, 0, 6] {
			assert_eq!(span(data.as_ptr(), 15, row), None);
		}
	}

	#[test]
	fn android_planar_yv12_reads_padded_rows_in_logical_channel_order() {
		let yv12 = [
			81, 81, 81, 81, 81, 81, 0, 0, 81, 81, 81, 81, 81, 81, 0, 0, 41, 41, 41, 41, 41, 41, 0, 0,
			41, 41, 41, 41, 41, 41, 0, 0, 240, 240, 240, 0, 110, 110, 110, 0, 90, 90, 90, 0, 240, 240,
			240, 0,
		];
		let plane = |offset: usize, row, size, len| {
			let data = &yv12[offset..];
			let span = |n| plane_span(data.as_ptr(), n, row, 1, (0, 0), size);
			assert_eq!(span(len - 1), None);
			&data[span(len).unwrap()]
		};
		let y = plane(0, 8, (6, 4), 30);
		let v = plane(32, 4, (3, 2), 7);
		let u = plane(40, 4, (3, 2), 7);
		let convert = super::super::yuv420_8bit_to_rgba8;
		let decode = |y, u, v| convert(6, 4, 1, false, false, y, 8, u, 4, v, 4);
		assert!(decode(&y[..29], u, v).is_err());
		assert!(decode(y, &u[..6], v).is_err());
		assert!(decode(y, u, &v[..6]).is_err());
		let image = decode(y, u, v).unwrap();
		let (top, bottom) = image.split_at(6 * 2 * 4);
		assert!(top.chunks_exact(4).all(|p| p == [254, 0, 0, 255]));
		assert!(bottom.chunks_exact(4).all(|p| p == [0, 0, 255, 255]));
	}

	#[test]
	fn android_accepts_requested_yuv_with_vendor_yv12_and_rejects_invalid_chroma() {
		let crop = (0, 0, 16, 8);
		assert_eq!(yuv420_geometry(35, 3, crop, 1, 2, 2), Some((16, 8, 2)));
		assert_eq!(yuv420_geometry(842094169, 3, crop, 1, 1, 1), Some((16, 8, 1)));
		assert_eq!(yuv420_geometry(842094169, 3, crop, 1, 2, 2), None);
		assert_eq!(yuv420_geometry(35, 3, crop, 1, 1, 2), None);
		assert_eq!(yuv420_geometry(35, 3, crop, 2, 2, 2), None);
		assert_eq!(yuv420_geometry(35, 3, crop, 1, 0, 0), None);
		assert_eq!(yuv420_geometry(36, 3, crop, 1, 2, 2), None);
		assert_eq!(yuv420_geometry(35, 2, crop, 1, 2, 2), None);
		assert_eq!(yuv420_geometry(35, 3, (-1, 0, 16, 8), 1, 2, 2), None);
		assert_eq!(yuv420_geometry(35, 3, (0, 0, 0, 8), 1, 2, 2), None);
	}

	#[test]
	fn android_initial_samples_stop_after_first_frame_and_reset() {
		let mut initial = Initial::new();
		initial.push(&[0, 0, 0, 2, 0x65, 0x88], 7);
		assert_eq!(initial.samples().unwrap().len(), 1);
		initial.clear_on_reset();
		assert!(initial.is_active());
		assert!(initial.samples().unwrap().is_empty());
		initial.push(&[1], 8);
		assert_eq!(initial.samples().unwrap().len(), 1);
		initial.disable();
		initial.clear_on_reset();
		initial.push(&[2], 9);
		assert!(!initial.is_active());
		assert!(initial.samples().is_none());
	}

	#[test]
	fn android_initial_samples_are_bounded() {
		let mut initial = Initial::new();
		for pts in 0..MAX_RECOVERY_PACKETS as u64 {
			initial.push(&[1], pts);
		}
		assert_eq!(initial.samples().unwrap().len(), MAX_RECOVERY_PACKETS);
		initial.push(&[2], 99);
		assert!(!initial.is_active());
		let mut taken = Initial::new();
		taken.push(&[3], 1);
		assert_eq!(taken.take().unwrap().len(), 1);
		assert!(!taken.is_active());
	}

	#[test]
	fn android_identifies_idr_for_bounded_recovery() {
		let idr = [0, 0, 0, 2, 0x65, 0x88];
		let non_idr = [0, 0, 0, 2, 0x41, 0x9a];
		let parameter_set = [0, 0, 0, 2, 0x67, 0x42];
		let with_parameter_set = [0, 0, 0, 2, 0x67, 0x42, 0, 0, 0, 2, 0x65, 0x88];
		assert!(is_idr(&idr, 4));
		assert!(!is_idr(&non_idr, 4));
		assert!(!is_idr(&parameter_set, 4));
		assert!(is_idr(&with_parameter_set, 4));
		assert!(!is_idr(&idr[..5], 4));
		assert!(!is_idr(&[], 4));
	}
}
