use crate::error::{Hwp2xError, Result};
use crate::model::{DocumentVersion, FileHeader};

pub const HWP5_SIGNATURE: &[u8] = b"HWP Document File";
pub const FILE_HEADER_LEN: usize = 256;

#[derive(Debug, Clone, Copy)]
pub struct Hwp5FileHeader {
    pub version: DocumentVersion,
    pub flags: u32,
}

impl Hwp5FileHeader {
    pub const FLAG_COMPRESSED: u32 = 1 << 0;
    pub const FLAG_ENCRYPTED: u32 = 1 << 1;
    pub const FLAG_DISTRIBUTION: u32 = 1 << 2;
    pub const FLAG_SCRIPT: u32 = 1 << 3;
    pub const FLAG_DRM: u32 = 1 << 4;
    pub const FLAG_XML_TEMPLATE: u32 = 1 << 5;
    pub const FLAG_HISTORY: u32 = 1 << 6;
    pub const FLAG_DIGITAL_SIGNATURE: u32 = 1 << 7;
    pub const FLAG_CERT_ENCRYPTED: u32 = 1 << 8;
    pub const FLAG_SIGNATURE_RESERVE: u32 = 1 << 9;
    pub const FLAG_CERT_DRM: u32 = 1 << 10;
    pub const FLAG_CCL: u32 = 1 << 11;
    pub const FLAG_MOBILE: u32 = 1 << 12;
    pub const FLAG_PRIVACY_SECURITY: u32 = 1 << 13;
    pub const FLAG_TRACK_CHANGES: u32 = 1 << 14;
    pub const FLAG_KOGL: u32 = 1 << 15;
    pub const FLAG_VIDEO_CONTROL: u32 = 1 << 16;
    pub const FLAG_TOC_FIELD: u32 = 1 << 17;

    pub fn parse(data: &[u8]) -> Result<Self> {
        let full = parse_model_file_header(data)?;
        Ok(Self {
            version: full.version,
            flags: full.flags,
        })
    }

    pub fn to_bytes(self) -> [u8; FILE_HEADER_LEN] {
        let mut buf = [0u8; FILE_HEADER_LEN];
        buf[..HWP5_SIGNATURE.len()].copy_from_slice(HWP5_SIGNATURE);
        let ver_raw: u32 = ((self.version.major as u32) << 24)
            | ((self.version.minor as u32) << 16)
            | ((self.version.build as u32) << 8)
            | (self.version.revision as u32);
        buf[32..36].copy_from_slice(&ver_raw.to_le_bytes());
        buf[36..40].copy_from_slice(&self.flags.to_le_bytes());
        buf
    }

    pub fn is_compressed(&self) -> bool {
        (self.flags & Self::FLAG_COMPRESSED) != 0
    }

    pub fn is_encrypted(&self) -> bool {
        (self.flags & Self::FLAG_ENCRYPTED) != 0
    }

    pub fn is_distribution(&self) -> bool {
        (self.flags & Self::FLAG_DISTRIBUTION) != 0
    }

    pub fn has_track_changes(&self) -> bool {
        (self.flags & Self::FLAG_TRACK_CHANGES) != 0
    }
}

/// Parse the complete 256-byte HWP 5.0 `FileHeader` stream into lossless [`FileHeader`].
pub fn parse_model_file_header(data: &[u8]) -> Result<FileHeader> {
    if data.len() < 40 {
        return Err(Hwp2xError::InvalidFormat(format!(
            "HWP 5.0 FileHeader too short: {} bytes",
            data.len()
        )));
    }
    if !data[..HWP5_SIGNATURE.len()].eq(HWP5_SIGNATURE) {
        return Err(Hwp2xError::InvalidFormat(
            "Invalid HWP 5.0 FileHeader signature".to_string(),
        ));
    }
    let ver_raw = u32::from_le_bytes([data[32], data[33], data[34], data[35]]);
    let version = DocumentVersion {
        major: ((ver_raw >> 24) & 0xFF) as u8,
        minor: ((ver_raw >> 16) & 0xFF) as u8,
        build: ((ver_raw >> 8) & 0xFF) as u8,
        revision: (ver_raw & 0xFF) as u8,
    };
    let flags = u32::from_le_bytes([data[36], data[37], data[38], data[39]]);
    let license_flags = if data.len() >= 44 {
        u32::from_le_bytes([data[40], data[41], data[42], data[43]])
    } else {
        0
    };
    let encrypt_version = if data.len() >= 48 {
        u32::from_le_bytes([data[44], data[45], data[46], data[47]])
    } else {
        0
    };
    let kogl_country = data.get(48).copied().unwrap_or(0);

    Ok(FileHeader {
        version,
        flags,
        license_flags,
        encrypt_version,
        kogl_country,
        raw_data: Some(data.to_vec()),
    })
}
