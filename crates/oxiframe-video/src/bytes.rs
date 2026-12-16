//! Kleiner Leser für Big-Endian-Felder in einem Puffer (MP4-Boxen, avcC).

use crate::VideoError;

/// Eine Box: Typ und Inhalt ohne Kopf.
pub type BoxRef<'a> = ([u8; 4], &'a [u8]);

pub struct Bytes<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Bytes<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }

    pub fn take(&mut self, n: usize) -> Result<&'a [u8], VideoError> {
        if n > self.remaining() {
            return Err(VideoError::invalid("Box abgeschnitten"));
        }
        let out = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(out)
    }

    pub fn skip(&mut self, n: usize) -> Result<(), VideoError> {
        self.take(n).map(|_| ())
    }

    pub fn u8(&mut self) -> Result<u8, VideoError> {
        Ok(self.take(1)?[0])
    }

    pub fn u16(&mut self) -> Result<u16, VideoError> {
        Ok(u16::from_be_bytes(
            self.take(2)?.try_into().unwrap_or([0; 2]),
        ))
    }

    pub fn u32(&mut self) -> Result<u32, VideoError> {
        Ok(u32::from_be_bytes(
            self.take(4)?.try_into().unwrap_or([0; 4]),
        ))
    }

    pub fn u64(&mut self) -> Result<u64, VideoError> {
        Ok(u64::from_be_bytes(
            self.take(8)?.try_into().unwrap_or([0; 8]),
        ))
    }

    pub fn i32(&mut self) -> Result<i32, VideoError> {
        Ok(self.u32()? as i32)
    }

    pub fn i64(&mut self) -> Result<i64, VideoError> {
        Ok(self.u64()? as i64)
    }

    pub fn fourcc(&mut self) -> Result<[u8; 4], VideoError> {
        Ok(self.take(4)?.try_into().unwrap_or([0; 4]))
    }

    /// Nächste Box im Puffer: (Typ, Inhalt ohne Kopf). `None` am Ende.
    pub fn next_box(&mut self) -> Result<Option<BoxRef<'a>>, VideoError> {
        if self.remaining() == 0 {
            return Ok(None);
        }
        if self.remaining() < 8 {
            // Füllbytes am Ende eines Containers (kommt in echten Dateien vor): ignorieren.
            self.pos = self.data.len();
            return Ok(None);
        }
        let size = self.u32()? as u64;
        let kind = self.fourcc()?;
        let header = if size == 1 { 16 } else { 8 };
        let size = match size {
            0 => (self.remaining() + 8) as u64,
            1 => self.u64()?,
            s => s,
        };
        if size < header {
            return Err(VideoError::invalid("Boxgröße kleiner als Kopf"));
        }
        let body =
            usize::try_from(size - header).map_err(|_| VideoError::invalid("Box zu groß"))?;
        Ok(Some((kind, self.take(body)?)))
    }
}
