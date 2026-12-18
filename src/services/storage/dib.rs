use super::RawBlobError;
use sha2::{Digest, Sha256};

// 第一个字节记录 DIBV5 的共享区起点，其余为 CF_DIB 的原始头和可选颜色掩码。
pub(crate) fn recipe(dib: &[u8], v5: &[u8]) -> Option<Vec<u8>> {
    if dib.len() < 40
        || v5.len() < 124
        || dib[..4] != 40u32.to_le_bytes()
        || v5[..4] != 124u32.to_le_bytes()
        || dib[4..16] != v5[4..16]
        || dib[12..14] != 1u16.to_le_bytes()
    {
        return None;
    }
    let width = u32::from_le_bytes(dib[4..8].try_into().ok()?) as usize;
    let rows = i32::from_le_bytes(dib[8..12].try_into().ok()?).unsigned_abs() as usize;
    let bits = u16::from_le_bytes(dib[14..16].try_into().ok()?) as usize;
    if !matches!(bits, 24 | 32) || !matches!(u32::from_le_bytes(v5[16..20].try_into().ok()?), 0 | 3)
    {
        return None;
    }
    let header = match u32::from_le_bytes(dib[16..20].try_into().ok()?) {
        0 => 40,
        3 => 52,
        _ => return None,
    };
    let size = width
        .checked_mul(bits)?
        .div_ceil(32)
        .checked_mul(4)?
        .checked_mul(rows)?;
    if size == 0
        || dib.len().checked_sub(header)? != size
        || !matches!(v5.len().checked_sub(size)?, 124 | 136)
    {
        return None;
    }
    let offset = [124usize, 136]
        .into_iter()
        .find(|&offset| v5.get(offset..offset + size) == Some(&dib[header..]))?;
    let mut result = vec![offset as u8];
    result.extend_from_slice(&dib[..header]);
    Some(result)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DibRecipe {
    recipe: Vec<u8>,
    pub length: u64,
    hash: [u8; 32],
}

impl DibRecipe {
    pub(crate) fn read(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<Option<Self>> {
        let Some(recipe) = row.get::<_, Option<Vec<u8>>>(index)? else {
            return Ok(None);
        };
        Ok(Some(Self {
            recipe,
            length: row.get::<_, i64>(index + 1)? as u64,
            hash: row.get(index + 2)?,
        }))
    }

    pub(crate) fn restore(&self, mut base: Vec<u8>) -> Result<Vec<u8>, RawBlobError> {
        let (&offset, header) = self.recipe.split_first().ok_or(RawBlobError::InvalidDib)?;
        let length = usize::try_from(self.length).map_err(|_| RawBlobError::InvalidDib)?;
        if !matches!(offset, 124 | 136)
            || !matches!(header.len(), 40 | 52)
            || length < header.len()
            || base.len().saturating_sub(offset as usize) < length - header.len()
            || base.len() < offset as usize
        {
            return Err(RawBlobError::InvalidDib);
        }
        let start = offset as usize;
        base.copy_within(start..start + (length - header.len()), header.len());
        base[..header.len()].copy_from_slice(header);
        base.truncate(length);
        if Sha256::digest(&base)[..] != self.hash {
            return Err(RawBlobError::InvalidDib);
        }
        Ok(base)
    }
}

pub(crate) fn restore(bytes: Vec<u8>, recipe: Option<DibRecipe>) -> Result<Vec<u8>, RawBlobError> {
    match recipe {
        Some(recipe) => recipe.restore(bytes),
        None => Ok(bytes),
    }
}
