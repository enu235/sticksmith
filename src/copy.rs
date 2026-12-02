//! OS-independent copy / verify core.

use std::alloc::{alloc_zeroed, dealloc, handle_alloc_error, Layout};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::thread;
use std::time::Duration;

/// Size of the block that is written last (it holds the partition table / ISO header).
pub const HOLD: u64 = 1024 * 1024;

/// Heap buffer with a guaranteed alignment (needed for FILE_FLAG_NO_BUFFERING).
pub struct AlignedBuf {
    ptr: *mut u8,
    layout: Layout,
    len: usize,
}

impl AlignedBuf {
    pub fn new(len: usize, align: usize) -> Self {
        assert!(len > 0);
        let layout = Layout::from_size_align(len, align).expect("invalid buffer layout");
        // SAFETY: layout has non-zero size.
        let ptr = unsafe { alloc_zeroed(layout) };
        if ptr.is_null() {
            handle_alloc_error(layout);
        }
        AlignedBuf { ptr, layout, len }
    }

    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: ptr is valid for len bytes, initialized (zeroed), owned by self,
        // and we hold &mut self.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

impl Drop for AlignedBuf {
    fn drop(&mut self) {
        // SAFETY: ptr was allocated with this layout.
        unsafe { dealloc(self.ptr, self.layout) }
    }
}

/// Error returned (wrapped in an `io::Error`) when the progress callback asks to stop.
#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cancelled")
    }
}

impl std::error::Error for Cancelled {}

/// True if `e` was produced by a progress callback returning `false`.
pub fn is_cancelled(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|r| r.is::<Cancelled>())
}

pub fn round_up(n: usize, multiple: usize) -> usize {
    n.div_ceil(multiple) * multiple
}

/// Read until `buf` is full or EOF. Returns the number of bytes read.
pub fn read_full<R: Read + ?Sized>(r: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

fn backoff(attempt: usize) -> Duration {
    if cfg!(test) {
        Duration::from_millis(1)
    } else {
        Duration::from_millis([500, 1000, 2000][attempt])
    }
}

fn with_context(what: &str, offset: u64, len: usize, e: io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("{what} failed at offset {offset} ({len} bytes): {e}"))
}

/// Run `op` (which must seek to `offset` itself); on failure retry up to 3 more
/// times with 0.5 s / 1 s / 2 s backoff. The final error names the offset and length.
fn with_retry<T>(
    what: &str,
    offset: u64,
    len: usize,
    mut op: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    let mut attempt = 0;
    loop {
        match op() {
            Ok(v) => return Ok(v),
            Err(e) if attempt >= 3 => return Err(with_context(what, offset, len, e)),
            Err(_) => {
                thread::sleep(backoff(attempt));
                attempt += 1;
            }
        }
    }
}

fn write_at<W: Write + Seek>(dst: &mut W, offset: u64, data: &[u8]) -> io::Result<()> {
    with_retry("write", offset, data.len(), || {
        dst.seek(SeekFrom::Start(offset))?;
        dst.write_all(data)
    })
}

/// Copy source bytes `[start, end)` to the same offsets in `dst`. `len` is the full
/// image length: the chunk that ends at `len` is zero-padded up to a sector multiple.
/// `start` and every chunk size must otherwise be sector aligned.
/// `on_progress` gets the number of source bytes done per chunk; `false` cancels.
/// Returns the number of bytes written (including padding).
#[allow(clippy::too_many_arguments)]
pub fn copy_range<R: Read + Seek, W: Write + Seek>(
    src: &mut R,
    dst: &mut W,
    start: u64,
    end: u64,
    len: u64,
    sector_size: usize,
    buf: &mut [u8],
    mut on_progress: impl FnMut(u64) -> bool,
) -> io::Result<u64> {
    assert!(sector_size > 0 && !buf.is_empty() && buf.len().is_multiple_of(sector_size));
    if !start.is_multiple_of(sector_size as u64) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "unaligned copy start"));
    }
    src.seek(SeekFrom::Start(start))?;
    let mut offset = start;
    let mut written = 0u64;
    while offset < end {
        let want = (end - offset).min(buf.len() as u64) as usize;
        let n = read_full(src, &mut buf[..want])
            .map_err(|e| with_context("read of source", offset, want, e))?;
        if n < want {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("source ended {} bytes before its expected length", end - offset - n as u64),
            ));
        }
        let padded = round_up(want, sector_size);
        debug_assert!(padded == want || offset + want as u64 == len);
        buf[want..padded].fill(0);
        write_at(dst, offset, &buf[..padded])?;
        written += padded as u64;
        offset += want as u64;
        if !on_progress(want as u64) {
            return Err(io::Error::other(Cancelled));
        }
    }
    Ok(written)
}

/// Copy exactly `len` bytes from `src` to `dst` front to back (final chunk zero-padded).
pub fn copy_image<R: Read + Seek, W: Write + Seek>(
    src: &mut R,
    dst: &mut W,
    len: u64,
    sector_size: usize,
    buf: &mut [u8],
    on_progress: impl FnMut(u64) -> bool,
) -> io::Result<u64> {
    copy_range(src, dst, 0, len, len, sector_size, buf, on_progress)
}

/// Copy the image but write the first `HOLD` bytes (partition table, ISO header) LAST:
/// body first, `flush`, then the held-back head, `flush`. Until the final write the
/// start of the target keeps whatever it had (zeros after preparation), so the OS never
/// sees a half-written partition table. `on_progress(is_head, bytes)` returns false to cancel.
pub fn copy_holdback<R: Read + Seek, W: Write + Seek>(
    src: &mut R,
    dst: &mut W,
    len: u64,
    sector_size: usize,
    buf: &mut [u8],
    mut on_progress: impl FnMut(bool, u64) -> bool,
    mut flush: impl FnMut(&mut W) -> io::Result<()>,
) -> io::Result<u64> {
    let hold = len.min(HOLD);
    if hold < len && !hold.is_multiple_of(sector_size as u64) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "sector size does not divide 1 MiB"));
    }
    let mut written = 0;
    if hold < len {
        written += copy_range(src, dst, hold, len, len, sector_size, buf, |n| on_progress(false, n))?;
        flush(dst).map_err(|e| io::Error::new(e.kind(), format!("flush failed: {e}")))?;
    }
    written += copy_range(src, dst, 0, hold, len, sector_size, buf, |n| on_progress(true, n))?;
    flush(dst).map_err(|e| io::Error::new(e.kind(), format!("flush failed: {e}")))?;
    Ok(written)
}

/// Overwrite `[start, start + len)` with zeros using `buf` (sector-aligned writes).
pub fn zero_range<W: Write + Seek>(dst: &mut W, start: u64, len: u64, buf: &mut [u8]) -> io::Result<()> {
    buf.fill(0);
    let end = start + len;
    let mut offset = start;
    while offset < end {
        let n = (end - offset).min(buf.len() as u64) as usize;
        write_at(dst, offset, &buf[..n])?;
        offset += n as u64;
    }
    Ok(())
}

/// Compare the first `len` bytes of `src` and `dev`. Reads from `dev` are
/// rounded up to `sector_size` and retried on failure. Returns `Ok(None)` if
/// identical, or `Ok(Some(offset))` with the offset of the first differing byte.
pub fn verify_image<R: Read, D: Read + Seek>(
    src: &mut R,
    dev: &mut D,
    len: u64,
    sector_size: usize,
    src_buf: &mut [u8],
    dev_buf: &mut [u8],
    mut on_progress: impl FnMut(u64) -> bool,
) -> io::Result<Option<u64>> {
    assert!(sector_size > 0 && !src_buf.is_empty());
    assert!(src_buf.len() == dev_buf.len() && src_buf.len().is_multiple_of(sector_size));
    let mut offset = 0u64;
    while offset < len {
        let want = (len - offset).min(src_buf.len() as u64) as usize;
        let n = read_full(src, &mut src_buf[..want])
            .map_err(|e| with_context("read of source", offset, want, e))?;
        if n < want {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("source ended early at offset {}", offset + n as u64),
            ));
        }
        let dev_want = round_up(want, sector_size);
        let m = with_retry("read-back", offset, dev_want, || {
            dev.seek(SeekFrom::Start(offset))?;
            read_full(dev, &mut dev_buf[..dev_want])
        })?;
        if m < want {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("device ended early at offset {}", offset + m as u64),
            ));
        }
        if let Some(i) = src_buf[..want]
            .iter()
            .zip(dev_buf[..want].iter())
            .position(|(a, b)| a != b)
        {
            return Ok(Some(offset + i as u64));
        }
        offset += want as u64;
        if !on_progress(want as u64) {
            return Err(io::Error::other(Cancelled));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Seek, SeekFrom};

    fn data(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i.wrapping_mul(31).wrapping_add(7)) as u8).collect()
    }

    fn src_file(bytes: &[u8]) -> std::fs::File {
        let mut f = tempfile::tempfile().unwrap();
        f.write_all(bytes).unwrap();
        f.seek(SeekFrom::Start(0)).unwrap();
        f
    }

    fn read_all(f: &mut std::fs::File) -> Vec<u8> {
        f.seek(SeekFrom::Start(0)).unwrap();
        let mut v = Vec::new();
        f.read_to_end(&mut v).unwrap();
        v
    }

    fn run_copy(len: usize, sector: usize, buf_len: usize) -> (Vec<u8>, Vec<u8>, u64, u64) {
        let src_bytes = data(len);
        let mut src = src_file(&src_bytes);
        let mut dst = tempfile::tempfile().unwrap();
        let mut buf = vec![0u8; buf_len];
        let mut progress = 0u64;
        let written =
            copy_image(&mut src, &mut dst, len as u64, sector, &mut buf, |n| {
            progress += n;
            true
        }).unwrap();
        (src_bytes, read_all(&mut dst), written, progress)
    }

    #[test]
    fn multiple_of_sector() {
        let (src, dst, written, progress) = run_copy(4096 * 3, 512, 1024);
        assert_eq!(dst.len(), src.len());
        assert_eq!(dst, src);
        assert_eq!(written, src.len() as u64);
        assert_eq!(progress, src.len() as u64);
    }

    #[test]
    fn not_multiple_of_sector_is_zero_padded() {
        let (src, dst, written, progress) = run_copy(2500, 512, 1024);
        assert_eq!(dst.len(), 2560);
        assert_eq!(written, 2560);
        assert_eq!(progress, 2500);
        assert_eq!(&dst[..2500], &src[..]);
        assert!(dst[2500..].iter().all(|&b| b == 0));
    }

    #[test]
    fn tiny_file_smaller_than_a_sector() {
        let (src, dst, written, _) = run_copy(10, 512, 1024);
        assert_eq!(dst.len(), 512);
        assert_eq!(written, 512);
        assert_eq!(&dst[..10], &src[..]);
        assert!(dst[10..].iter().all(|&b| b == 0));
    }

    #[test]
    fn short_source_is_an_error() {
        let mut src = src_file(&data(100));
        let mut dst = tempfile::tempfile().unwrap();
        let mut buf = vec![0u8; 512];
        let err = copy_image(&mut src, &mut dst, 200, 512, &mut buf, |_| true).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn verify_ok_and_detects_flipped_byte() {
        let len = 2500usize;
        let src_bytes = data(len);
        let mut src = src_file(&src_bytes);
        let mut dst = tempfile::tempfile().unwrap();
        let mut buf = vec![0u8; 1024];
        copy_image(&mut src, &mut dst, len as u64, 512, &mut buf, |_| true).unwrap();

        let mut a = vec![0u8; 1024];
        let mut b = vec![0u8; 1024];

        // Identical.
        src.seek(SeekFrom::Start(0)).unwrap();
        dst.seek(SeekFrom::Start(0)).unwrap();
        let r = verify_image(&mut src, &mut dst, len as u64, 512, &mut a, &mut b, |_| true).unwrap();
        assert_eq!(r, None);

        // Flip one byte at offset 1500.
        let mut all = read_all(&mut dst);
        all[1500] ^= 0xFF;
        dst.seek(SeekFrom::Start(0)).unwrap();
        dst.write_all(&all).unwrap();

        src.seek(SeekFrom::Start(0)).unwrap();
        dst.seek(SeekFrom::Start(0)).unwrap();
        let r = verify_image(&mut src, &mut dst, len as u64, 512, &mut a, &mut b, |_| true).unwrap();
        assert_eq!(r, Some(1500));

        // A flipped padding byte (beyond len) is ignored.
        all[1500] ^= 0xFF;
        all[2550] ^= 0xFF;
        dst.seek(SeekFrom::Start(0)).unwrap();
        dst.write_all(&all).unwrap();
        src.seek(SeekFrom::Start(0)).unwrap();
        dst.seek(SeekFrom::Start(0)).unwrap();
        let r = verify_image(&mut src, &mut dst, len as u64, 512, &mut a, &mut b, |_| true).unwrap();
        assert_eq!(r, None);
    }
    #[test]
    fn cancellation_stops_copy_and_verify() {
        let len = 4096usize;
        let mut src = src_file(&data(len));
        let mut dst = tempfile::tempfile().unwrap();
        let mut buf = vec![0u8; 1024];
        let mut calls = 0;
        let err = copy_image(&mut src, &mut dst, len as u64, 512, &mut buf, |_| {
            calls += 1;
            calls < 2
        })
        .unwrap_err();
        assert!(is_cancelled(&err));
        assert_eq!(calls, 2);
        assert_eq!(read_all(&mut dst).len(), 2048);

        src.seek(SeekFrom::Start(0)).unwrap();
        dst.seek(SeekFrom::Start(0)).unwrap();
        let mut b = vec![0u8; 1024];
        let err = verify_image(&mut src, &mut dst, 2048, 512, &mut buf, &mut b, |_| false).unwrap_err();
        assert!(is_cancelled(&err));
        assert!(!is_cancelled(&io::Error::other("x")));
    }

    // ---- hold-back / retry tests with a recording destination ----

    #[derive(Default)]
    struct Rec {
        data: Vec<u8>,
        pos: u64,
        log: Vec<(u64, usize)>,
        fail_at: Option<u64>,
        fail_left: usize,
        always_fail_at: Option<u64>,
    }

    impl Write for Rec {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            if Some(self.pos) == self.always_fail_at {
                return Err(io::Error::other("Incorrect function. (os error 1)"));
            }
            if Some(self.pos) == self.fail_at && self.fail_left > 0 {
                self.fail_left -= 1;
                return Err(io::Error::other("transient"));
            }
            let end = self.pos as usize + b.len();
            if self.data.len() < end {
                self.data.resize(end, 0xEE);
            }
            self.data[self.pos as usize..end].copy_from_slice(b);
            self.log.push((self.pos, b.len()));
            self.pos += b.len() as u64;
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Seek for Rec {
        fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
            if let SeekFrom::Start(p) = from {
                self.pos = p;
            }
            Ok(self.pos)
        }
    }

    fn holdback(len: usize, sector: usize, rec: &mut Rec) -> io::Result<(u64, u64, usize)> {
        let bytes = data(len);
        let mut src = io::Cursor::new(bytes);
        let mut buf = vec![0u8; 64 * 1024];
        let mut progress = 0u64;
        let mut flushes = 0usize;
        let written = copy_holdback(
            &mut src,
            rec,
            len as u64,
            sector,
            &mut buf,
            |_, n| {
                progress += n;
                true
            },
            |_| {
                flushes += 1;
                Ok(())
            },
        )?;
        Ok((written, progress, flushes))
    }

    #[test]
    fn holdback_writes_first_block_last_and_data_matches() {
        for sector in [512usize, 4096] {
            let len = 3 * HOLD as usize + 100;
            let mut rec = Rec::default();
            let (written, progress, flushes) = holdback(len, sector, &mut rec).unwrap();
            let padded = round_up(len, sector);
            assert_eq!(written, padded as u64);
            assert_eq!(progress, len as u64);
            assert_eq!(flushes, 2);
            assert_eq!(rec.data.len(), padded);
            assert_eq!(&rec.data[..len], &data(len)[..]);
            assert!(rec.data[len..].iter().all(|&b| b == 0));
            // The last write is the held-back head; everything before it is at offset >= HOLD.
            let (last_off, last_len) = *rec.log.last().unwrap();
            assert_eq!((last_off, last_len as u64), (HOLD - 64 * 1024, 64 * 1024));
            let head_writes = rec.log.iter().rev().take_while(|(o, _)| *o < HOLD).count();
            assert_eq!(head_writes, (HOLD / (64 * 1024)) as usize);
            assert!(rec.log[..rec.log.len() - head_writes].iter().all(|(o, _)| *o >= HOLD));
        }
    }

    #[test]
    fn holdback_small_and_boundary_sizes() {
        for len in [10usize, 511, 1000, HOLD as usize - 1, HOLD as usize, HOLD as usize + 1] {
            let mut rec = Rec::default();
            let (written, progress, _) = holdback(len, 512, &mut rec).unwrap();
            let padded = round_up(len, 512);
            assert_eq!(written, padded as u64, "len {len}");
            assert_eq!(progress, len as u64);
            assert_eq!(&rec.data[..len], &data(len)[..]);
            assert!(rec.data[len..].iter().all(|&b| b == 0));
            assert_eq!(rec.data.len(), padded);
        }
    }

    #[test]
    fn write_retries_transient_failures() {
        let mut rec = Rec { fail_at: Some(2 * HOLD), fail_left: 3, ..Default::default() };
        holdback(3 * HOLD as usize, 512, &mut rec).unwrap();
        assert_eq!(&rec.data[..], &data(3 * HOLD as usize)[..]);
        // One more failure than the retry budget is fatal and names the offset and length.
        let mut rec = Rec { fail_at: Some(2 * HOLD), fail_left: 4, ..Default::default() };
        let err = holdback(3 * HOLD as usize, 512, &mut rec).unwrap_err();
        assert!(err.to_string().contains("offset 2097152"), "{err}");
    }

    #[test]
    fn persistent_write_failure_reports_offset_and_length() {
        let mut rec = Rec { always_fail_at: Some(HOLD + 64 * 1024), ..Default::default() };
        let err = holdback(3 * HOLD as usize, 512, &mut rec).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("write failed at offset 1114112 (65536 bytes)"), "{msg}");
        assert!(msg.contains("Incorrect function"), "{msg}");
        // The head was never written.
        assert!(rec.log.iter().all(|(o, _)| *o >= HOLD));
    }

    #[test]
    fn zero_range_writes_zeros() {
        let mut rec = Rec { data: vec![0xAA; 4096], ..Default::default() };
        let mut buf = vec![1u8; 1024];
        zero_range(&mut rec, 512, 2560, &mut buf).unwrap();
        assert!(rec.data[512..3072].iter().all(|&b| b == 0));
        assert_eq!(rec.data[0], 0xAA);
        assert_eq!(rec.data[3072], 0xAA);
    }
}
