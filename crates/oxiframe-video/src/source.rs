//! Leseschnittstelle: Die Kette liest die Datei nur stückweise über [`ByteSource::read_at`]. So
//! muss ein Film (mehrere GB) nie ganz im Speicher liegen; im WASM-Modul bietet der Host die
//! Funktion als Import an (siehe `docs/wasm-video.md`, Abschnitt Vertrag).

use crate::VideoError;

/// Quelle mit wahlfreiem Lesezugriff.
pub trait ByteSource {
    /// Länge der Datei in Bytes.
    fn len(&self) -> u64;

    /// Liest ab `offset` höchstens `buf.len()` Bytes nach `buf`. Rückgabe: Zahl der gelesenen
    /// Bytes; weniger als verlangt nur am Dateiende (0 = `offset` liegt am oder hinter dem Ende).
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, String>;

    /// `true`, wenn die Datei leer ist.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Liest genau `buf.len()` Bytes ab `offset`, sonst Fehler „abgeschnitten“.
pub fn read_exact_at(src: &dyn ByteSource, offset: u64, buf: &mut [u8]) -> Result<(), VideoError> {
    let mut done = 0;
    while done < buf.len() {
        let pos = offset
            .checked_add(done as u64)
            .ok_or_else(|| VideoError::invalid("Offset zu groß"))?;
        let n = src.read_at(pos, &mut buf[done..]).map_err(VideoError::Io)?;
        if n == 0 {
            return Err(VideoError::invalid("Datei abgeschnitten"));
        }
        if n > buf.len() - done {
            return Err(VideoError::Io(
                "read_at lieferte mehr Bytes als verlangt".into(),
            ));
        }
        done += n;
    }
    Ok(())
}

/// Datei im Speicher (Tests, Fallback-Operation des WASM-Moduls).
pub struct SliceSource<'a>(pub &'a [u8]);

impl ByteSource for SliceSource<'_> {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, String> {
        let Ok(start) = usize::try_from(offset) else {
            return Ok(0);
        };
        if start >= self.0.len() {
            return Ok(0);
        }
        let n = buf.len().min(self.0.len() - start);
        buf[..n].copy_from_slice(&self.0[start..start + n]);
        Ok(n)
    }
}

/// Datei auf der Platte (nur nativ auf Unix und Windows, Feature `std-fs`). Lesen ohne gemeinsame Dateiposition
/// (`pread` bzw. `seek_read`): Jeder Thread öffnet am besten seine eigene `FileSource`.
#[cfg(all(feature = "std-fs", any(unix, windows)))]
pub struct FileSource {
    file: std::fs::File,
    len: u64,
}

#[cfg(all(feature = "std-fs", any(unix, windows)))]
impl FileSource {
    pub fn open(path: &std::path::Path) -> Result<Self, VideoError> {
        let file = std::fs::File::open(path)
            .map_err(|e| VideoError::Io(format!("{}: {e}", path.display())))?;
        let len = file
            .metadata()
            .map_err(|e| VideoError::Io(format!("{}: {e}", path.display())))?
            .len();
        Ok(Self { file, len })
    }
}

#[cfg(all(feature = "std-fs", any(unix, windows)))]
impl ByteSource for FileSource {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, String> {
        #[cfg(unix)]
        use std::os::unix::fs::FileExt;
        #[cfg(windows)]
        use std::os::windows::fs::FileExt;
        if offset >= self.len {
            return Ok(0);
        }
        let want = buf
            .len()
            .min((self.len - offset).min(usize::MAX as u64) as usize);
        let mut done = 0;
        while done < want {
            #[cfg(unix)]
            let r = self
                .file
                .read_at(&mut buf[done..want], offset + done as u64);
            #[cfg(windows)]
            let r = self
                .file
                .seek_read(&mut buf[done..want], offset + done as u64);
            match r {
                Ok(0) => break,
                Ok(n) => done += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        Ok(done)
    }
}

/// Zählt Aufrufe und gelesene Bytes einer Quelle (Messung, Tests).
pub struct CountingSource<'a> {
    pub inner: &'a dyn ByteSource,
    pub calls: std::cell::Cell<u64>,
    pub bytes: std::cell::Cell<u64>,
}

impl<'a> CountingSource<'a> {
    pub fn new(inner: &'a dyn ByteSource) -> Self {
        Self {
            inner,
            calls: Default::default(),
            bytes: Default::default(),
        }
    }
}

impl ByteSource for CountingSource<'_> {
    fn len(&self) -> u64 {
        self.inner.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, String> {
        let n = self.inner.read_at(offset, buf)?;
        self.calls.set(self.calls.get() + 1);
        self.bytes.set(self.bytes.get() + n as u64);
        Ok(n)
    }
}
