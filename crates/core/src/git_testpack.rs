//! Test helper: writes a pack (and its index) into a repository in which one blob is stored as a chain of deltas
//! whose base claims to be huge while holding a few bytes. Reading such an object by the book means sizing buffers
//! from what the pack says about itself, which is how a few hundred bytes of pack could make a program allocate
//! gigabytes. The packs are made here, with plain bytes, so no binary file is kept in the repository.

use sha1::{Digest, Sha1};
use std::path::Path;

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut out = [0u8; 20];
    out.copy_from_slice(&Sha1::digest(data));
    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for b in data {
        crc ^= u32::from(*b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for x in data {
        a = (a + u32::from(*x)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

/// A zlib stream that holds `data` in one stored block (data must be shorter than 64 KiB).
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let len = u16::try_from(data.len()).expect("short data");
    let mut out = vec![0x78, 0x01, 0x01];
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&(!len).to_le_bytes());
    out.extend_from_slice(data);
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

/// The header of a pack entry: the kind (3 = blob, 6 = offset delta) and the size it claims.
fn entry_header(kind: u8, size: u64) -> Vec<u8> {
    let mut size = size;
    let mut b = (kind << 4) | (size & 0x0F) as u8;
    size >>= 4;
    let mut out = Vec::new();
    while size > 0 {
        out.push(b | 0x80);
        b = (size & 0x7F) as u8;
        size >>= 7;
    }
    out.push(b);
    out
}

/// The size numbers at the start of a delta.
fn delta_varint(mut n: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let b = (n & 0x7F) as u8;
        n >>= 7;
        if n == 0 {
            out.push(b);
            return out;
        }
        out.push(b | 0x80);
    }
}

/// How far back the base of an offset delta is.
fn offset(mut n: u64) -> Vec<u8> {
    let mut out = vec![(n & 0x7F) as u8];
    n >>= 7;
    while n > 0 {
        n -= 1;
        out.push(0x80 | (n & 0x7F) as u8);
        n >>= 7;
    }
    out.reverse();
    out
}

/// Makes the blob `blob_hex` (whose text is `content`) a delta chain of `depth` steps on a base that claims to be
/// `claimed` bytes, and removes the loose copy of it.
pub(crate) fn craft(work: &Path, blob_hex: &str, content: &[u8], claimed: u64, depth: usize) {
    let mut entries: Vec<([u8; 20], u32, Vec<u8>)> = Vec::new();
    let mut body = Vec::new();
    let mut at = 12u32;
    let mut raw = entry_header(3, claimed);
    raw.extend(zlib_stored(content));
    entries.push((sha1(b"fake-base"), at, raw.clone()));
    body.extend(&raw);
    let (mut prev_at, mut prev_size) = (at, claimed);
    at += raw.len() as u32;
    for i in 0..depth {
        let last = i + 1 == depth;
        let result = if last { content.len() as u64 } else { claimed };
        let mut delta = delta_varint(prev_size);
        delta.extend(delta_varint(result));
        delta.push(u8::try_from(content.len()).expect("short content"));
        delta.extend_from_slice(content);
        let mut raw = entry_header(6, delta.len() as u64);
        raw.extend(offset(u64::from(at - prev_at)));
        raw.extend(zlib_stored(&delta));
        let oid = if last {
            let mut id = [0u8; 20];
            for (k, b) in id.iter_mut().enumerate() {
                *b = u8::from_str_radix(&blob_hex[2 * k..2 * k + 2], 16).expect("hex");
            }
            id
        } else {
            sha1(format!("fake-{i}").as_bytes())
        };
        entries.push((oid, at, raw.clone()));
        body.extend(&raw);
        prev_at = at;
        prev_size = result;
        at += raw.len() as u32;
    }
    let mut pack = b"PACK".to_vec();
    pack.extend(2u32.to_be_bytes());
    pack.extend((entries.len() as u32).to_be_bytes());
    pack.extend(&body);
    let pack_sum = sha1(&pack);
    pack.extend(pack_sum);

    entries.sort_by_key(|e| e.0);
    let mut idx = vec![0xFF, b't', b'O', b'c'];
    idx.extend(2u32.to_be_bytes());
    let mut seen = 0u32;
    for first in 0..=255u8 {
        seen += entries.iter().filter(|e| e.0[0] == first).count() as u32;
        idx.extend(seen.to_be_bytes());
    }
    for e in &entries {
        idx.extend(e.0);
    }
    for e in &entries {
        idx.extend(crc32(&e.2).to_be_bytes());
    }
    for e in &entries {
        idx.extend(e.1.to_be_bytes());
    }
    idx.extend(pack_sum);
    let idx_sum = sha1(&idx);
    idx.extend(idx_sum);

    let dir = work.join(".git").join("objects").join("pack");
    std::fs::create_dir_all(&dir).unwrap();
    let name: String = pack_sum.iter().map(|b| format!("{b:02x}")).collect();
    std::fs::write(dir.join(format!("pack-{name}.pack")), pack).unwrap();
    std::fs::write(dir.join(format!("pack-{name}.idx")), idx).unwrap();
    remove_loose(work, blob_hex);
}

/// Makes the blob `blob_hex` (whose text is `content`, shorter than 128 bytes) a one-entry pack in which it is stored as a
/// change of `base_hex` that names its base by id (a `REF_DELTA`), and removes the loose copy of the blob. The base
/// (`base_len` bytes) is not in the pack: a reader has to find it elsewhere, as a loose object.
pub(crate) fn craft_ref_delta(
    work: &Path,
    blob_hex: &str,
    content: &[u8],
    base_hex: &str,
    base_len: u64,
) {
    let hex = |h: &str| -> [u8; 20] {
        let mut id = [0u8; 20];
        for (k, b) in id.iter_mut().enumerate() {
            *b = u8::from_str_radix(&h[2 * k..2 * k + 2], 16).expect("hex");
        }
        id
    };
    let mut delta = delta_varint(base_len);
    delta.extend(delta_varint(content.len() as u64));
    delta.push(
        u8::try_from(content.len())
            .ok()
            .filter(|n| *n < 128)
            .expect("short content"),
    );
    delta.extend_from_slice(content);
    let mut raw = entry_header(7, delta.len() as u64);
    raw.extend(hex(base_hex));
    raw.extend(zlib_stored(&delta));
    let mut pack = b"PACK".to_vec();
    pack.extend(2u32.to_be_bytes());
    pack.extend(1u32.to_be_bytes());
    pack.extend(&raw);
    let pack_sum = sha1(&pack);
    pack.extend(pack_sum);

    let oid = hex(blob_hex);
    let mut idx = vec![0xFF, b't', b'O', b'c'];
    idx.extend(2u32.to_be_bytes());
    for first in 0..=255u8 {
        idx.extend(u32::from(first >= oid[0]).to_be_bytes());
    }
    idx.extend(oid);
    idx.extend(crc32(&raw).to_be_bytes());
    idx.extend(12u32.to_be_bytes());
    idx.extend(pack_sum);
    let idx_sum = sha1(&idx);
    idx.extend(idx_sum);

    let dir = work.join(".git").join("objects").join("pack");
    std::fs::create_dir_all(&dir).unwrap();
    let name: String = pack_sum.iter().map(|b| format!("{b:02x}")).collect();
    std::fs::write(dir.join(format!("pack-{name}.pack")), pack).unwrap();
    std::fs::write(dir.join(format!("pack-{name}.idx")), idx).unwrap();
    remove_loose(work, blob_hex);
}

fn remove_loose(work: &Path, hex: &str) {
    let loose = work
        .join(".git")
        .join("objects")
        .join(&hex[..2])
        .join(&hex[2..]);
    if loose.exists() {
        let mut perm = std::fs::metadata(&loose).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        std::fs::set_permissions(&loose, perm).unwrap();
        std::fs::remove_file(loose).unwrap();
    }
}

/// Replaces the first pack name in the `PNAM` chunk of a `multi-pack-index` with `name`, which must be as long as the
/// name it replaces (so no offset moves). Returns the name that was there.
pub(crate) fn rename_pack_in_multi_pack_index(midx: &Path, name: &str) -> String {
    let mut data = std::fs::read(midx).unwrap();
    assert_eq!(&data[..4], b"MIDX", "not a multi-pack-index");
    let chunks = usize::from(data[6]);
    let mut start = None;
    for i in 0..=chunks {
        let at = 12 + 12 * i;
        if &data[at..at + 4] == b"PNAM" {
            let mut off = [0u8; 8];
            off.copy_from_slice(&data[at + 4..at + 12]);
            start = Some(usize::try_from(u64::from_be_bytes(off)).unwrap());
        }
    }
    let start = start.expect("a PNAM chunk");
    let end = start
        + data[start..]
            .iter()
            .position(|b| *b == 0)
            .expect("a NUL-terminated name");
    let old = String::from_utf8(data[start..end].to_vec()).unwrap();
    assert_eq!(
        old.len(),
        name.len(),
        "the new name must be as long as {old}"
    );
    data[start..end].copy_from_slice(name.as_bytes());
    let mut perm = std::fs::metadata(midx).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    perm.set_readonly(false);
    std::fs::set_permissions(midx, perm).unwrap();
    std::fs::write(midx, data).unwrap();
    old
}
