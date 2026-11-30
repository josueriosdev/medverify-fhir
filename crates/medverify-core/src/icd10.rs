//! The CDC ICD-10-CM code list as a sorted, fixed-width table.
//!
//! A compiled set is a 64-byte header followed by one 8-byte record per code. Each record holds
//! the undotted upper-case code, padded with zero bytes, so byte order equals code order. The
//! header names the release, the record count and the SHA-256 of the records. Loading reads the
//! file into an anonymous mapping, checks every record and the digest, then makes the mapping
//! read-only.

use memmap2::{Mmap, MmapOptions};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, BufRead, Read, Write};
use std::path::Path;

const HEADER: usize = 64;
const WIDTH: usize = 8;
const MAGIC: &[u8; 8] = b"MVICD101";
const RELEASE_BYTES: usize = 16;
const MAX_CODE: usize = 7;

/// The FHIR code system URI for ICD-10-CM.
pub const SYSTEM: &str = "http://hl7.org/fhir/sid/icd-10-cm";
/// The HL7 OID spelling of the same code system.
pub const SYSTEM_OID: &str = "urn:oid:2.16.840.1.113883.6.90";

/// What a compiled set must contain to be accepted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Expected<'a> {
    pub release: &'a str,
    pub count: usize,
    /// SHA-256 of the record payload, when pinned.
    pub payload_sha256: Option<[u8; 32]>,
}

impl Expected<'static> {
    /// The CDC FY2027 billable code list (icd10cm-codes-2027.txt).
    pub const FY2027: Self = Self {
        release: "FY2027",
        count: 74_879,
        payload_sha256: Some(FY2027_PAYLOAD_SHA256),
    };
}

/// SHA-256 of the 74,879 sorted FY2027 records, from the hash-verified CDC archive.
pub const FY2027_PAYLOAD_SHA256: [u8; 32] = [
    0x5d, 0x09, 0xaf, 0xda, 0x09, 0x6e, 0xf7, 0xc9, 0xde, 0xe2, 0xb9, 0x09, 0x1c, 0xf6, 0xd6, 0x23,
    0xf5, 0xbf, 0xd1, 0x06, 0x87, 0x49, 0x4d, 0xd4, 0x25, 0x4c, 0x80, 0xf3, 0xf6, 0xb9, 0xbb, 0x42,
];

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// A code as stored: undotted, upper case, zero padded.
pub type Record = [u8; WIDTH];

/// The stored form of a CDC source code (`[A-Z][A-Z0-9]{2,6}`), or `None` for any other text.
fn source_record(code: &[u8]) -> Option<Record> {
    if !(3..=MAX_CODE).contains(&code.len())
        || !code[0].is_ascii_uppercase()
        || !code[1..]
            .iter()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
    {
        return None;
    }
    let mut record = [0; WIDTH];
    record[..code.len()].copy_from_slice(code);
    Some(record)
}

/// Why a submitted code is not a member.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodeError {
    /// Not an ICD-10-CM code shape: wrong characters, lower case, or a misplaced dot.
    Malformed,
    /// Well formed, but absent from the loaded release.
    Unknown,
}

/// The stored form of a submitted code. Both the dotted (`G40.919`) and undotted (`G40919`)
/// spellings are accepted. A dot must follow the third character and precede at least one more.
pub fn normalize(code: &str) -> Result<Record, CodeError> {
    let bytes = code.as_bytes();
    let undotted: Vec<u8> = match bytes.iter().position(|&byte| byte == b'.') {
        None => bytes.to_vec(),
        Some(3) if bytes.len() > 4 => [&bytes[..3], &bytes[4..]].concat(),
        Some(_) => return Err(CodeError::Malformed),
    };
    if undotted.contains(&b'.') {
        return Err(CodeError::Malformed);
    }
    source_record(&undotted).ok_or(CodeError::Malformed)
}

fn header(release: &str, count: u32, digest: &[u8]) -> io::Result<[u8; HEADER]> {
    let release = release.as_bytes();
    if release.is_empty()
        || release.len() > RELEASE_BYTES
        || !release.iter().all(u8::is_ascii_alphanumeric)
    {
        return Err(invalid("invalid ICD-10-CM release name"));
    }
    let mut h = [0; HEADER];
    h[..8].copy_from_slice(MAGIC);
    h[8..10].copy_from_slice(&1_u16.to_le_bytes());
    h[10..12].copy_from_slice(&(WIDTH as u16).to_le_bytes());
    h[12..16].copy_from_slice(&count.to_le_bytes());
    h[16..16 + release.len()].copy_from_slice(release);
    h[32..].copy_from_slice(digest);
    Ok(h)
}

/// Read a CDC code list (`CODE<whitespace>DESCRIPTION` per line) into sorted records, rejecting
/// malformed lines and duplicates.
pub fn read_source(source: impl BufRead) -> io::Result<Vec<Record>> {
    let mut records = Vec::new();
    for line in source.split(b'\n') {
        let line = line?;
        let line = line.strip_suffix(b"\r").unwrap_or(&line);
        let code_end = line
            .iter()
            .position(u8::is_ascii_whitespace)
            .ok_or_else(|| invalid("CDC record without a description"))?;
        let description = &line[code_end..];
        if description.iter().all(u8::is_ascii_whitespace) {
            return Err(invalid("CDC record without a description"));
        }
        records.push(source_record(&line[..code_end]).ok_or_else(|| invalid("invalid CDC code"))?);
    }
    records.sort_unstable();
    if records.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(invalid("duplicate CDC code"));
    }
    Ok(records)
}

/// Write sorted, distinct records as a compiled set for `release`.
pub fn write_set(mut output: impl Write, release: &str, records: &[Record]) -> io::Result<()> {
    if records.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(invalid("ICD-10-CM records are not sorted and distinct"));
    }
    let count = u32::try_from(records.len()).map_err(|_| invalid("too many ICD-10-CM codes"))?;
    let payload = records.as_flattened();
    output.write_all(&header(release, count, &Sha256::digest(payload))?)?;
    output.write_all(payload)
}

/// A loaded, verified ICD-10-CM release.
pub struct Icd10Set {
    map: Mmap,
}

impl Icd10Set {
    /// Load a compiled set and check it against `expected`. A different release, count or
    /// pinned digest, a short or long file, an unsorted or repeated record, or a record that is
    /// not a code shape is rejected.
    pub fn open(path: impl AsRef<Path>, expected: &Expected<'_>) -> io::Result<Self> {
        let mut file = File::open(path)?;
        let length = file.metadata()?.len();
        let mut h = [0; HEADER];
        file.read_exact(&mut h)?;
        let count = u32::from_le_bytes(h[12..16].try_into().unwrap());
        if h != header(expected.release, count, &h[32..])? {
            return Err(invalid("invalid ICD-10-CM set header or release"));
        }
        if count as usize != expected.count {
            return Err(invalid("ICD-10-CM set count differs from the release"));
        }
        if u64::from(count) * WIDTH as u64 + HEADER as u64 != length {
            return Err(invalid("ICD-10-CM set length differs from its count"));
        }
        let size = usize::try_from(length).map_err(|_| invalid("set exceeds address space"))?;
        let mut map = MmapOptions::new().len(size).populate().map_anon()?;
        map[..HEADER].copy_from_slice(&h);
        file.read_exact(&mut map[HEADER..])?;
        if file.read(&mut [0])? != 0 {
            return Err(invalid("ICD-10-CM set grew during read"));
        }
        let digest: [u8; 32] = Sha256::digest(&map[HEADER..]).into();
        if digest[..] != h[32..]
            || expected
                .payload_sha256
                .is_some_and(|pinned| pinned != digest)
        {
            return Err(invalid("ICD-10-CM set SHA-256 mismatch"));
        }
        let records = map[HEADER..].as_chunks::<WIDTH>().0;
        let mut previous: Option<&Record> = None;
        for record in records {
            let len = record.iter().position(|&b| b == 0).unwrap_or(WIDTH);
            if len > MAX_CODE
                || record[len..].iter().any(|&b| b != 0)
                || source_record(&record[..len]) != Some(*record)
                || previous.is_some_and(|previous| previous >= record)
            {
                return Err(invalid("invalid or unsorted ICD-10-CM record"));
            }
            previous = Some(record);
        }
        Ok(Self {
            map: map.make_read_only()?,
        })
    }

    pub fn records(&self) -> &[Record] {
        self.map[HEADER..].as_chunks::<WIDTH>().0
    }

    pub fn len(&self) -> usize {
        self.records().len()
    }

    pub fn is_empty(&self) -> bool {
        self.records().is_empty()
    }

    pub fn release(&self) -> &str {
        let release = &self.map[16..32];
        let end = release
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(RELEASE_BYTES);
        std::str::from_utf8(&release[..end]).expect("validated release name")
    }

    /// The exact file bytes, for receipt digests.
    pub fn file_bytes(&self) -> &[u8] {
        &self.map
    }

    pub fn payload_sha256(&self) -> [u8; 32] {
        self.map[32..HEADER].try_into().unwrap()
    }

    /// Whether `code`, in either spelling, is a member of the loaded release.
    pub fn check(&self, code: &str) -> Result<(), CodeError> {
        let record = normalize(code)?;
        self.records()
            .binary_search(&record)
            .map(|_| ())
            .map_err(|_| CodeError::Unknown)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const SOURCE: &[u8] = b"A000    Cholera due to Vibrio cholerae 01, biovar cholerae\r\n\
G40919  Epilepsy, unspecified, intractable, without status epilepticus\r\n\
N3941   Urge incontinence\r\n\
G4733   Obstructive sleep apnea (adult) (pediatric)\r\n";

    fn expected(count: usize) -> Expected<'static> {
        Expected {
            release: "FY2027",
            count,
            payload_sha256: None,
        }
    }

    fn compiled(directory: &Path) -> std::path::PathBuf {
        let path = directory.join("icd10.bin");
        let records = read_source(Cursor::new(SOURCE)).unwrap();
        write_set(File::create(&path).unwrap(), "FY2027", &records).unwrap();
        path
    }

    #[test]
    fn accepts_both_spellings_and_rejects_malformed_or_unknown_codes() {
        let directory = tempfile::tempdir().unwrap();
        let set = Icd10Set::open(compiled(directory.path()), &expected(4)).unwrap();
        assert_eq!((set.len(), set.release()), (4, "FY2027"));
        for code in ["G40.919", "G40919", "N39.41", "A000", "A00.0", "G47.33"] {
            assert_eq!(set.check(code), Ok(()), "{code}");
        }
        for code in ["G40.91", "G40", "Z00.00", "A001"] {
            assert_eq!(set.check(code), Err(CodeError::Unknown), "{code}");
        }
        for code in [
            "g40.919",
            "G4.0919",
            "G40.",
            "G40..919",
            "G40.9.19",
            "G40 919",
            "",
            "G40.91999",
            "640.919",
            ".G40919",
            "G40-919",
        ] {
            assert_eq!(set.check(code), Err(CodeError::Malformed), "{code}");
        }
    }

    #[test]
    fn rejects_wrong_release_count_digest_truncation_and_substitution() {
        let directory = tempfile::tempdir().unwrap();
        let path = compiled(directory.path());
        let original = std::fs::read(&path).unwrap();
        let wrong_release = Expected {
            release: "FY2026",
            ..expected(4)
        };
        assert!(Icd10Set::open(&path, &wrong_release).is_err());
        assert!(Icd10Set::open(&path, &expected(5)).is_err());
        let pinned = Expected {
            payload_sha256: Some([7; 32]),
            ..expected(4)
        };
        assert!(Icd10Set::open(&path, &pinned).is_err());

        let rewrite = |bytes: &[u8]| {
            std::fs::write(&path, bytes).unwrap();
            Icd10Set::open(&path, &expected(4))
        };
        // Truncation, extension and a substituted record with its digest left in place.
        assert!(rewrite(&original[..original.len() - WIDTH]).is_err());
        assert!(rewrite(&[&original[..], &[0; WIDTH]].concat()).is_err());
        let mut substituted = original.clone();
        substituted[HEADER..HEADER + 4].copy_from_slice(b"A001");
        assert!(rewrite(&substituted).is_err());

        // A duplicate or out-of-order record is rejected even with a matching digest.
        let mut records = read_source(Cursor::new(SOURCE)).unwrap();
        records[1] = records[0];
        let payload = records.as_flattened();
        let mut duplicated = header("FY2027", 4, &Sha256::digest(payload))
            .unwrap()
            .to_vec();
        duplicated.extend_from_slice(payload);
        assert!(rewrite(&duplicated).is_err());
        assert!(rewrite(&original).is_ok());
    }

    #[test]
    fn source_rejects_duplicates_and_malformed_lines() {
        assert!(read_source(Cursor::new(&b"A000  One\nA000  Two\n"[..])).is_err());
        assert!(read_source(Cursor::new(&b"a000  One\n"[..])).is_err());
        assert!(read_source(Cursor::new(&b"A000\n"[..])).is_err());
        assert!(read_source(Cursor::new(&b"A0.00  One\n"[..])).is_err());
        assert!(write_set(Vec::new(), "FY2027", &[*b"B000\0\0\0\0", *b"A000\0\0\0\0"]).is_err());
    }
}
