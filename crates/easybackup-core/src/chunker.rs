//! Content-defined chunking.
//!
//! Files are split on boundaries chosen by the data itself (a rolling "gear"
//! hash) rather than at fixed offsets. Inserting a byte near the start of a
//! large file therefore only rewrites the chunk it lands in, so the rest of the
//! file still deduplicates against the previous snapshot.

use std::io::Read;

use crate::error::{Error, Result};

const fn gear_table() -> [u64; 256] {
    let mut table = [0u64; 256];
    let mut state: u64 = 0x2545_F491_4F6C_DD1D;
    let mut i = 0;
    while i < 256 {
        // splitmix64, evaluated at compile time so the table is a constant.
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        table[i] = z ^ (z >> 31);
        i += 1;
    }
    table
}

static GEAR: [u64; 256] = gear_table();

/// Chunk size targets. `average` must be a power of two.
#[derive(Debug, Clone, Copy)]
pub struct ChunkConfig {
    pub min: usize,
    pub average: usize,
    pub max: usize,
    mask_strict: u64,
    mask_loose: u64,
}

impl ChunkConfig {
    pub const DEFAULT_MIN: usize = 128 * 1024;
    pub const DEFAULT_AVERAGE: usize = 1024 * 1024;
    pub const DEFAULT_MAX: usize = 4 * 1024 * 1024;

    /// Panics if `average` is not a power of two between 1 KiB and 1 GiB, or if
    /// the sizes are not ordered `min <= average <= max`.
    pub fn new(min: usize, average: usize, max: usize) -> Self {
        assert!(average.is_power_of_two(), "average chunk size must be a power of two");
        assert!((1024..=1 << 30).contains(&average), "average chunk size out of range");
        assert!(min <= average && average <= max, "chunk sizes must satisfy min <= average <= max");

        // Two masks, as in FastCDC: before the average size we demand more zero
        // bits (cut rarely), after it we demand fewer (cut soon). That pulls the
        // size distribution towards the average instead of leaving it geometric.
        let bits = average.trailing_zeros();
        Self {
            min,
            average,
            max,
            mask_strict: (1u64 << (bits + 2)) - 1,
            mask_loose: (1u64 << bits.saturating_sub(2)) - 1,
        }
    }

    /// Offset of the first byte *after* the chunk that starts at `data[0]`.
    fn cut_point(&self, data: &[u8]) -> usize {
        if data.len() <= self.min {
            return data.len();
        }
        let max = data.len().min(self.max);
        let normal = data.len().min(self.average);

        let mut hash = 0u64;
        let mut i = self.min;
        while i < normal {
            hash = (hash << 1).wrapping_add(GEAR[data[i] as usize]);
            if hash & self.mask_strict == 0 {
                return i + 1;
            }
            i += 1;
        }
        while i < max {
            hash = (hash << 1).wrapping_add(GEAR[data[i] as usize]);
            if hash & self.mask_loose == 0 {
                return i + 1;
            }
            i += 1;
        }
        max
    }
}

impl Default for ChunkConfig {
    fn default() -> Self {
        Self::new(Self::DEFAULT_MIN, Self::DEFAULT_AVERAGE, Self::DEFAULT_MAX)
    }
}

/// Splits a reader into content-defined chunks.
pub struct Chunker<R> {
    reader: R,
    config: ChunkConfig,
    buffer: Vec<u8>,
    eof: bool,
}

impl<R: Read> Chunker<R> {
    pub fn new(reader: R, config: ChunkConfig) -> Self {
        Self { reader, config, buffer: Vec::with_capacity(config.max), eof: false }
    }

    /// Returns the next chunk, or `None` once the reader is exhausted.
    pub fn next_chunk(&mut self) -> Result<Option<Vec<u8>>> {
        self.fill()?;
        if self.buffer.is_empty() {
            return Ok(None);
        }
        let cut = self.config.cut_point(&self.buffer);
        let chunk: Vec<u8> = self.buffer.drain(..cut).collect();
        Ok(Some(chunk))
    }

    fn fill(&mut self) -> Result<()> {
        let mut scratch = [0u8; 64 * 1024];
        while !self.eof && self.buffer.len() < self.config.max {
            let want = (self.config.max - self.buffer.len()).min(scratch.len());
            match self.reader.read(&mut scratch[..want]) {
                Ok(0) => self.eof = true,
                Ok(n) => self.buffer.extend_from_slice(&scratch[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(Error::io("could not read input while chunking", e)),
            }
        }
        Ok(())
    }
}

/// The content address of a chunk: lowercase hex BLAKE3.
pub fn hash_chunk(data: &[u8]) -> String {
    blake3::hash(data).to_hex().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pseudo_random(len: usize, seed: u64) -> Vec<u8> {
        let mut out = Vec::with_capacity(len);
        let mut state = seed | 1;
        while out.len() < len {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            out.extend_from_slice(&state.to_le_bytes());
        }
        out.truncate(len);
        out
    }

    fn chunk_all(data: &[u8], config: ChunkConfig) -> Vec<Vec<u8>> {
        let mut chunker = Chunker::new(data, config);
        let mut chunks = Vec::new();
        while let Some(chunk) = chunker.next_chunk().unwrap() {
            chunks.push(chunk);
        }
        chunks
    }

    fn small_config() -> ChunkConfig {
        ChunkConfig::new(1024, 4096, 16 * 1024)
    }

    #[test]
    fn chunks_reassemble_into_the_original() {
        let data = pseudo_random(700 * 1024, 42);
        let chunks = chunk_all(&data, small_config());
        assert!(chunks.len() > 10, "expected many chunks, got {}", chunks.len());
        assert_eq!(chunks.concat(), data);
    }

    #[test]
    fn chunk_sizes_respect_the_configured_bounds() {
        let config = small_config();
        let data = pseudo_random(700 * 1024, 7);
        let chunks = chunk_all(&data, config);
        for chunk in &chunks[..chunks.len() - 1] {
            assert!(chunk.len() >= config.min, "chunk shorter than min: {}", chunk.len());
            assert!(chunk.len() <= config.max, "chunk longer than max: {}", chunk.len());
        }
    }

    #[test]
    fn an_insertion_only_disturbs_nearby_chunks() {
        let config = small_config();
        let original = pseudo_random(600 * 1024, 99);
        let mut edited = original.clone();
        edited.splice(3000..3000, *b"a new byte run appears here");

        let before: Vec<String> =
            chunk_all(&original, config).iter().map(|c| hash_chunk(c)).collect();
        let after: Vec<String> = chunk_all(&edited, config).iter().map(|c| hash_chunk(c)).collect();

        let shared = after.iter().filter(|h| before.contains(h)).count();
        assert!(
            shared * 10 >= before.len() * 8,
            "expected most chunks to survive an edit, {shared} of {} did",
            before.len()
        );
    }

    #[test]
    fn empty_input_yields_no_chunks() {
        assert!(chunk_all(&[], small_config()).is_empty());
    }

    #[test]
    fn short_input_yields_one_chunk() {
        let data = b"hello world".to_vec();
        let chunks = chunk_all(&data, small_config());
        assert_eq!(chunks, vec![data]);
    }

    #[test]
    fn chunking_is_deterministic_regardless_of_read_sizes() {
        let config = small_config();
        let data = pseudo_random(300 * 1024, 5);
        let direct = chunk_all(&data, config);

        // A reader that dribbles out a few bytes at a time must produce the
        // same boundaries as one that hands over the whole buffer.
        struct Trickle<'a> {
            data: &'a [u8],
            step: usize,
        }
        impl std::io::Read for Trickle<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = self.step.min(buf.len()).min(self.data.len());
                buf[..n].copy_from_slice(&self.data[..n]);
                self.data = &self.data[n..];
                Ok(n)
            }
        }

        let mut chunker = Chunker::new(Trickle { data: &data, step: 37 }, config);
        let mut trickled = Vec::new();
        while let Some(chunk) = chunker.next_chunk().unwrap() {
            trickled.push(chunk);
        }
        assert_eq!(direct, trickled);
    }
}
