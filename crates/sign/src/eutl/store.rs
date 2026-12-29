//! Compact local EUTL cache and refresh. Index metadata is small; certificate bytes are read on demand.

use super::parse::{
    AssertMode, CriteriaList, ParsedTsl, QualRule, ServiceKind, ServiceStatus, StatusSlice,
};
use super::qc;
use der::{Decode, Encode};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, Mutex};

#[cfg(not(target_arch = "wasm32"))]
use super::parse::RawService;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

pub const CACHE_FILE: &str = "eutl-v1.bin";
pub const DEFAULT_LOTL_URL: &str = "https://ec.europa.eu/tools/lotl/eu-lotl.xml";

const MAGIC: &[u8; 8] = b"RDEUTL01";
const CACHE_VERSION: u32 = 1;
const MAX_INDEX_BYTES: usize = 16 * 1024 * 1024;
const MAX_CERTS_BYTES: usize = 32 * 1024 * 1024;
const MAX_RECORDS: usize = 32_768;
const MAX_TSP_NAMES: usize = 16_384;
const MAX_TSP_NAME_BYTES: usize = 256;
const MAX_IDENTIFIER_BYTES: usize = 1024;
const MAX_CERT_DER_BYTES: usize = 64 * 1024;
const MAX_SLICES: usize = 64;
const MAX_RULES: usize = 64;
const MAX_CRITERIA_ITEMS: usize = 64;
const MAX_CRITERIA_DEPTH: usize = 8;
#[cfg(not(target_arch = "wasm32"))]
const MAX_TSL_BYTES: usize = 16 * 1024 * 1024;
#[cfg(not(target_arch = "wasm32"))]
const MAX_TOTAL_TSL_BYTES: usize = 96 * 1024 * 1024;
#[cfg(not(target_arch = "wasm32"))]
const MAX_PIVOT_TOTAL_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EutlMeta {
    pub lotl_sequence: u64,
    pub updated_at: i64,
    pub next_update: Option<i64>,
    pub territories_ok: u16,
    pub territories_total: u16,
    pub missing_territories: Vec<String>,
    pub service_count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustRecord {
    pub territory: [u8; 2],
    pub tsp_idx: u32,
    pub kind: ServiceKind,
    pub cert_sha256: [u8; 32],
    pub spki_sha256: [u8; 32],
    pub subject_sha256: [u8; 32],
    pub cert_offset: u32,
    pub cert_len: u32,
    pub slices: Vec<StatusSlice>,
}

enum CertBacking {
    #[cfg(not(target_arch = "wasm32"))]
    File {
        path: PathBuf,
        base_offset: u64,
        len: u32,
        certs_sha256: [u8; 32],
    },
    Memory(Vec<u8>),
}

pub struct EutlStore {
    meta: EutlMeta,
    tsp_names: Vec<String>,
    records: Vec<TrustRecord>,
    backing: CertBacking,
}

struct HeaderInfo {
    index_len: u32,
    index_sha256: [u8; 32],
    certs_len: u32,
    certs_sha256: [u8; 32],
}

fn sha256(data: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(data);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

struct BinWriter {
    out: Vec<u8>,
}

impl BinWriter {
    fn new() -> Self {
        Self { out: Vec::new() }
    }

    fn u8(&mut self, value: u8) {
        self.out.push(value);
    }

    fn u16(&mut self, value: u16) {
        self.out.extend_from_slice(&value.to_le_bytes());
    }

    fn u32(&mut self, value: u32) {
        self.out.extend_from_slice(&value.to_le_bytes());
    }

    fn u64(&mut self, value: u64) {
        self.out.extend_from_slice(&value.to_le_bytes());
    }

    fn i64(&mut self, value: i64) {
        self.out.extend_from_slice(&value.to_le_bytes());
    }

    fn bytes(&mut self, value: &[u8]) {
        self.out.extend_from_slice(value);
    }

    fn string(&mut self, value: &str, max: usize) -> Result<(), String> {
        let bytes = value.as_bytes();
        if bytes.len() > max || bytes.len() > u16::MAX as usize {
            return Err("EUTL cache string too long".into());
        }
        self.u16(bytes.len() as u16);
        self.bytes(bytes);
        Ok(())
    }
}

struct BinReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BinReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or("EUTL cache index truncated")?;
        let slice = self
            .data
            .get(self.pos..end)
            .ok_or("EUTL cache index truncated")?;
        self.pos = end;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, String> {
        let bytes = self.take(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn u32(&mut self) -> Result<u32, String> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn i64(&mut self) -> Result<i64, String> {
        let bytes = self.take(8)?;
        let mut array = [0u8; 8];
        array.copy_from_slice(bytes);
        Ok(i64::from_le_bytes(array))
    }

    fn hash(&mut self) -> Result<[u8; 32], String> {
        let bytes = self.take(32)?;
        let mut out = [0u8; 32];
        out.copy_from_slice(bytes);
        Ok(out)
    }

    fn string(&mut self, max: usize) -> Result<String, String> {
        let len = self.u16()? as usize;
        if len > max {
            return Err("EUTL cache string too long".into());
        }
        let bytes = self.take(len)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| "EUTL cache string is not UTF-8".into())
    }

    fn finish(&self) -> Result<(), String> {
        if self.pos == self.data.len() {
            Ok(())
        } else {
            Err("EUTL cache index has trailing bytes".into())
        }
    }
}

fn encode_criteria(
    writer: &mut BinWriter,
    criteria: &CriteriaList,
    depth: usize,
) -> Result<(), String> {
    if depth > MAX_CRITERIA_DEPTH {
        return Err("qualification criteria too deep".into());
    }
    writer.u8(criteria.assert_mode.as_u8());
    if criteria.key_usages.len() > MAX_CRITERIA_ITEMS {
        return Err("too many key usage criteria".into());
    }
    writer.u8(criteria.key_usages.len() as u8);
    for &(mask, expected) in &criteria.key_usages {
        writer.u16(mask);
        writer.u16(expected);
    }
    if criteria.policy_sets.len() > MAX_CRITERIA_ITEMS {
        return Err("too many policy sets".into());
    }
    writer.u8(criteria.policy_sets.len() as u8);
    for set in &criteria.policy_sets {
        if set.len() > MAX_CRITERIA_ITEMS {
            return Err("policy set too large".into());
        }
        writer.u8(set.len() as u8);
        for item in set {
            writer.string(item, MAX_IDENTIFIER_BYTES)?;
        }
    }
    if criteria.ekus.len() > MAX_CRITERIA_ITEMS {
        return Err("too many EKU criteria".into());
    }
    writer.u8(criteria.ekus.len() as u8);
    for set in &criteria.ekus {
        if set.len() > MAX_CRITERIA_ITEMS {
            return Err("EKU set too large".into());
        }
        writer.u8(set.len() as u8);
        for item in set {
            writer.string(item, MAX_IDENTIFIER_BYTES)?;
        }
    }
    if criteria.children.len() > MAX_CRITERIA_ITEMS {
        return Err("too many nested criteria".into());
    }
    writer.u8(criteria.children.len() as u8);
    for child in &criteria.children {
        encode_criteria(writer, child, depth + 1)?;
    }
    Ok(())
}

fn decode_criteria(reader: &mut BinReader<'_>, depth: usize) -> Result<CriteriaList, String> {
    if depth > MAX_CRITERIA_DEPTH {
        return Err("qualification criteria too deep".into());
    }
    let assert_mode =
        AssertMode::from_u8(reader.u8()?).ok_or("invalid qualification assert mode")?;
    let key_count = reader.u8()? as usize;
    if key_count > MAX_CRITERIA_ITEMS {
        return Err("too many key usage criteria".into());
    }
    let mut key_usages = Vec::with_capacity(key_count);
    for _ in 0..key_count {
        let mask = reader.u16()?;
        let expected = reader.u16()?;
        key_usages.push((mask, expected));
    }
    let policy_count = reader.u8()? as usize;
    if policy_count > MAX_CRITERIA_ITEMS {
        return Err("too many policy sets".into());
    }
    let mut policy_sets = Vec::with_capacity(policy_count);
    for _ in 0..policy_count {
        let count = reader.u8()? as usize;
        if count > MAX_CRITERIA_ITEMS {
            return Err("policy set too large".into());
        }
        let mut set = Vec::with_capacity(count);
        for _ in 0..count {
            set.push(reader.string(MAX_IDENTIFIER_BYTES)?);
        }
        policy_sets.push(set);
    }
    let eku_count = reader.u8()? as usize;
    if eku_count > MAX_CRITERIA_ITEMS {
        return Err("too many EKU criteria".into());
    }
    let mut ekus = Vec::with_capacity(eku_count);
    for _ in 0..eku_count {
        let count = reader.u8()? as usize;
        if count > MAX_CRITERIA_ITEMS {
            return Err("EKU set too large".into());
        }
        let mut set = Vec::with_capacity(count);
        for _ in 0..count {
            set.push(reader.string(MAX_IDENTIFIER_BYTES)?);
        }
        ekus.push(set);
    }
    let child_count = reader.u8()? as usize;
    if child_count > MAX_CRITERIA_ITEMS {
        return Err("too many nested criteria".into());
    }
    let mut children = Vec::with_capacity(child_count);
    for _ in 0..child_count {
        children.push(decode_criteria(reader, depth + 1)?);
    }
    Ok(CriteriaList {
        assert_mode,
        key_usages,
        policy_sets,
        ekus,
        children,
    })
}

fn encode_slice(writer: &mut BinWriter, slice: &StatusSlice) -> Result<(), String> {
    writer.i64(slice.start_unix);
    writer.u8(slice.status.as_u8());
    writer.u8(slice.asi_flags);
    if slice.rules.len() > MAX_RULES {
        return Err("too many qualification rules".into());
    }
    writer.u8(slice.rules.len() as u8);
    for rule in &slice.rules {
        writer.u16(rule.qualifiers);
        encode_criteria(writer, &rule.criteria, 0)?;
    }
    Ok(())
}

fn decode_slice(reader: &mut BinReader<'_>) -> Result<StatusSlice, String> {
    let start_unix = reader.i64()?;
    let status = ServiceStatus::from_u8(reader.u8()?).ok_or("invalid service status")?;
    let asi_flags = reader.u8()?;
    let rule_count = reader.u8()? as usize;
    if rule_count > MAX_RULES {
        return Err("too many qualification rules".into());
    }
    let mut rules = Vec::with_capacity(rule_count);
    for _ in 0..rule_count {
        let qualifiers = reader.u16()?;
        let criteria = decode_criteria(reader, 0)?;
        rules.push(QualRule {
            qualifiers,
            criteria,
        });
    }
    Ok(StatusSlice {
        start_unix,
        status,
        asi_flags,
        rules,
    })
}

fn encode_header(meta: &EutlMeta, info: &HeaderInfo) -> Result<Vec<u8>, String> {
    if meta.missing_territories.len() > 1024 {
        return Err("too many missing territories".into());
    }
    let mut writer = BinWriter::new();
    writer.bytes(MAGIC);
    writer.u32(CACHE_VERSION);
    writer.u64(meta.lotl_sequence);
    writer.i64(meta.updated_at);
    match meta.next_update {
        Some(value) => {
            writer.u8(1);
            writer.i64(value);
        }
        None => writer.u8(0),
    }
    writer.u16(meta.territories_ok);
    writer.u16(meta.territories_total);
    writer.u16(meta.missing_territories.len() as u16);
    for missing in &meta.missing_territories {
        writer.string(missing, 64)?;
    }
    writer.u64(meta.service_count as u64);
    writer.u32(info.index_len);
    writer.bytes(&info.index_sha256);
    writer.u32(info.certs_len);
    writer.bytes(&info.certs_sha256);
    Ok(writer.out)
}

fn read_array<R: Read, const N: usize>(reader: &mut R) -> Result<[u8; N], String> {
    let mut buf = [0u8; N];
    reader
        .read_exact(&mut buf)
        .map_err(|e| format!("invalid EUTL cache header: {e}"))?;
    Ok(buf)
}

fn read_u8<R: Read>(reader: &mut R) -> Result<u8, String> {
    let buf: [u8; 1] = read_array(reader)?;
    Ok(buf[0])
}

fn read_u16<R: Read>(reader: &mut R) -> Result<u16, String> {
    Ok(u16::from_le_bytes(read_array(reader)?))
}

fn read_u32<R: Read>(reader: &mut R) -> Result<u32, String> {
    Ok(u32::from_le_bytes(read_array(reader)?))
}

fn read_u64<R: Read>(reader: &mut R) -> Result<u64, String> {
    Ok(u64::from_le_bytes(read_array(reader)?))
}

fn read_i64<R: Read>(reader: &mut R) -> Result<i64, String> {
    Ok(i64::from_le_bytes(read_array(reader)?))
}

fn read_string<R: Read>(reader: &mut R, max: usize) -> Result<String, String> {
    let len = read_u16(reader)? as usize;
    if len > max {
        return Err("EUTL cache string too long".into());
    }
    let mut buf = vec![0u8; len];
    reader
        .read_exact(&mut buf)
        .map_err(|e| format!("invalid EUTL cache header: {e}"))?;
    String::from_utf8(buf).map_err(|_| "EUTL cache string is not UTF-8".into())
}

fn read_header_from<R: Read>(reader: &mut R) -> Result<(EutlMeta, HeaderInfo), String> {
    let magic: [u8; 8] = read_array(reader)?;
    if &magic != MAGIC {
        return Err("not an EUTL cache file".into());
    }
    let version = read_u32(reader)?;
    if version != CACHE_VERSION {
        return Err("unsupported EUTL cache version".into());
    }
    let lotl_sequence = read_u64(reader)?;
    let updated_at = read_i64(reader)?;
    let next_update = match read_u8(reader)? {
        0 => None,
        1 => Some(read_i64(reader)?),
        _ => return Err("invalid EUTL cache timestamp flag".into()),
    };
    let territories_ok = read_u16(reader)?;
    let territories_total = read_u16(reader)?;
    let missing_count = read_u16(reader)? as usize;
    if missing_count > 1024 {
        return Err("too many missing territories in cache".into());
    }
    let mut missing_territories = Vec::with_capacity(missing_count);
    for _ in 0..missing_count {
        missing_territories.push(read_string(reader, 64)?);
    }
    let service_count_u64 = read_u64(reader)?;
    let service_count =
        usize::try_from(service_count_u64).map_err(|_| "invalid cache service count")?;
    if service_count > MAX_RECORDS {
        return Err("invalid cache service count".into());
    }
    let index_len = read_u32(reader)?;
    let index_sha256: [u8; 32] = read_array(reader)?;
    let certs_len = read_u32(reader)?;
    let certs_sha256: [u8; 32] = read_array(reader)?;
    if index_len as usize > MAX_INDEX_BYTES {
        return Err("EUTL cache index too large".into());
    }
    if certs_len as usize > MAX_CERTS_BYTES {
        return Err("EUTL cache certificates too large".into());
    }
    let meta = EutlMeta {
        lotl_sequence,
        updated_at,
        next_update,
        territories_ok,
        territories_total,
        missing_territories,
        service_count,
    };
    Ok((
        meta,
        HeaderInfo {
            index_len,
            index_sha256,
            certs_len,
            certs_sha256,
        },
    ))
}

fn encode_index(tsp_names: &[String], records: &[TrustRecord]) -> Result<Vec<u8>, String> {
    if tsp_names.len() > MAX_TSP_NAMES {
        return Err("too many TSP names".into());
    }
    if records.len() > MAX_RECORDS {
        return Err("too many trust records".into());
    }
    let mut writer = BinWriter::new();
    writer.u32(tsp_names.len() as u32);
    for name in tsp_names {
        writer.string(name, MAX_TSP_NAME_BYTES)?;
    }
    writer.u32(records.len() as u32);
    for record in records {
        writer.bytes(&record.territory);
        writer.u32(record.tsp_idx);
        writer.u8(record.kind.as_u8());
        writer.bytes(&record.cert_sha256);
        writer.bytes(&record.spki_sha256);
        writer.bytes(&record.subject_sha256);
        writer.u32(record.cert_offset);
        writer.u32(record.cert_len);
        if record.slices.len() > MAX_SLICES {
            return Err("too many service history slices".into());
        }
        writer.u8(record.slices.len() as u8);
        for slice in &record.slices {
            encode_slice(&mut writer, slice)?;
        }
    }
    Ok(writer.out)
}

fn decode_index(data: &[u8], certs_len: u32) -> Result<(Vec<String>, Vec<TrustRecord>), String> {
    let mut reader = BinReader::new(data);
    let tsp_count = reader.u32()? as usize;
    if tsp_count > MAX_TSP_NAMES {
        return Err("too many TSP names".into());
    }
    let mut tsp_names = Vec::with_capacity(tsp_count);
    for _ in 0..tsp_count {
        tsp_names.push(reader.string(MAX_TSP_NAME_BYTES)?);
    }
    let record_count = reader.u32()? as usize;
    if record_count > MAX_RECORDS {
        return Err("too many trust records".into());
    }
    let mut records = Vec::with_capacity(record_count);
    let mut previous_subject: Option<[u8; 32]> = None;
    for _ in 0..record_count {
        let territory_bytes = reader.take(2)?;
        let territory = [territory_bytes[0], territory_bytes[1]];
        let tsp_idx = reader.u32()?;
        if tsp_idx as usize >= tsp_names.len() {
            return Err("trust record references an unknown TSP".into());
        }
        let kind = ServiceKind::from_u8(reader.u8()?).ok_or("invalid trust record kind")?;
        let cert_sha256 = reader.hash()?;
        let spki_sha256 = reader.hash()?;
        let subject_sha256 = reader.hash()?;
        let cert_offset = reader.u32()?;
        let cert_len = reader.u32()?;
        if cert_len == 0 || cert_len as usize > MAX_CERT_DER_BYTES {
            return Err("invalid certificate length in EUTL cache".into());
        }
        if cert_offset as u64 + cert_len as u64 > certs_len as u64 {
            return Err("certificate span exceeds EUTL cache section".into());
        }
        if let Some(previous) = previous_subject
            && previous > subject_sha256
        {
            return Err("trust records are not sorted by subject".into());
        }
        previous_subject = Some(subject_sha256);
        let slice_count = reader.u8()? as usize;
        if slice_count > MAX_SLICES {
            return Err("too many service history slices".into());
        }
        let mut slices = Vec::with_capacity(slice_count);
        let mut previous_start: Option<i64> = None;
        for _ in 0..slice_count {
            let slice = decode_slice(&mut reader)?;
            if let Some(previous) = previous_start
                && slice.start_unix > previous
            {
                return Err("status slices are not sorted".into());
            }
            previous_start = Some(slice.start_unix);
            slices.push(slice);
        }
        records.push(TrustRecord {
            territory,
            tsp_idx,
            kind,
            cert_sha256,
            spki_sha256,
            subject_sha256,
            cert_offset,
            cert_len,
            slices,
        });
    }
    reader.finish()?;
    Ok((tsp_names, records))
}

#[cfg(not(target_arch = "wasm32"))]
fn read_regular_bounded(path: &Path, max: usize) -> Result<Vec<u8>, String> {
    let metadata =
        std::fs::symlink_metadata(path).map_err(|e| format!("could not stat file: {e}"))?;
    if !metadata.file_type().is_file() {
        return Err("not a regular file".into());
    }
    let file = std::fs::File::open(path).map_err(|e| format!("could not open file: {e}"))?;
    let mut reader = file.take((max as u64).saturating_add(1));
    let mut buf = Vec::new();
    reader
        .read_to_end(&mut buf)
        .map_err(|e| format!("could not read file: {e}"))?;
    if buf.len() > max {
        return Err("file is too large".into());
    }
    Ok(buf)
}

impl EutlStore {
    pub fn meta(&self) -> &EutlMeta {
        &self.meta
    }

    pub fn tsp_name(&self, record: &TrustRecord) -> &str {
        self.tsp_names
            .get(record.tsp_idx as usize)
            .map(String::as_str)
            .unwrap_or("")
    }

    pub fn is_territory_missing(&self, cc: &str) -> bool {
        let cc = cc.trim();
        self.meta
            .missing_territories
            .iter()
            .any(|missing| missing.eq_ignore_ascii_case(cc))
    }

    pub fn find_by_subject_sha256(
        &self,
        kind: ServiceKind,
        subject_sha256: &[u8; 32],
    ) -> Vec<&TrustRecord> {
        let start = self
            .records
            .partition_point(|record| record.subject_sha256 < *subject_sha256);
        let mut out = Vec::new();
        for record in self.records.get(start..).unwrap_or(&[]) {
            if record.subject_sha256 != *subject_sha256 {
                break;
            }
            if record.kind == kind {
                out.push(record);
            }
        }
        out
    }

    pub fn find_by_cert_sha256(
        &self,
        kind: ServiceKind,
        cert_sha256: &[u8; 32],
    ) -> Option<&TrustRecord> {
        self.records
            .iter()
            .find(|record| record.kind == kind && record.cert_sha256 == *cert_sha256)
    }

    pub fn anchors_for_subjects(
        &self,
        kind: ServiceKind,
        subject_hashes: &[[u8; 32]],
    ) -> Vec<(usize, Vec<u8>)> {
        let mut out = Vec::new();
        let mut seen_indices = HashSet::new();
        for subject in subject_hashes {
            let start = self
                .records
                .partition_point(|record| record.subject_sha256 < *subject);
            let mut index = start;
            while let Some(record) = self.records.get(index) {
                if record.subject_sha256 != *subject {
                    break;
                }
                if record.kind == kind
                    && seen_indices.insert(index)
                    && let Ok(der) = self.read_cert_der(record)
                {
                    out.push((index, der));
                }
                index += 1;
            }
        }
        out
    }

    pub fn record(&self, idx: usize) -> &TrustRecord {
        &self.records[idx]
    }

    pub fn read_cert_der(&self, record: &TrustRecord) -> Result<Vec<u8>, String> {
        let len = record.cert_len as usize;
        if len == 0 || len > MAX_CERT_DER_BYTES {
            return Err("invalid certificate length".into());
        }
        let start = record.cert_offset as usize;
        let der = match &self.backing {
            #[cfg(not(target_arch = "wasm32"))]
            CertBacking::File {
                path,
                base_offset,
                len: backing_len,
                ..
            } => {
                let end = start.checked_add(len).ok_or("certificate span overflow")?;
                if end as u64 > *backing_len as u64 {
                    return Err("certificate exceeds cache backing section".into());
                }
                use std::io::{Seek, SeekFrom};
                let mut file = std::fs::File::open(path)
                    .map_err(|e| format!("could not open EUTL cache: {e}"))?;
                file.seek(SeekFrom::Start(*base_offset + record.cert_offset as u64))
                    .map_err(|e| format!("could not seek EUTL cache: {e}"))?;
                let mut buf = vec![0u8; len];
                file.read_exact(&mut buf)
                    .map_err(|e| format!("could not read EUTL certificate: {e}"))?;
                buf
            }
            CertBacking::Memory(memory) => {
                let end = start.checked_add(len).ok_or("certificate span overflow")?;
                let slice = memory
                    .get(start..end)
                    .ok_or("certificate exceeds cache section")?;
                slice.to_vec()
            }
        };
        if sha256(&der) != record.cert_sha256 {
            return Err("certificate digest mismatch in EUTL cache".into());
        }
        Ok(der)
    }

    fn read_certs_section(&self) -> Result<Vec<u8>, String> {
        match &self.backing {
            #[cfg(not(target_arch = "wasm32"))]
            CertBacking::File {
                path,
                base_offset,
                len,
                certs_sha256,
            } => {
                if *len as usize > MAX_CERTS_BYTES {
                    return Err("certificate section too large".into());
                }
                use std::io::{Seek, SeekFrom};
                let mut file = std::fs::File::open(path)
                    .map_err(|e| format!("could not open EUTL cache: {e}"))?;
                file.seek(SeekFrom::Start(*base_offset))
                    .map_err(|e| format!("could not seek EUTL cache: {e}"))?;
                let mut buf = vec![0u8; *len as usize];
                file.read_exact(&mut buf)
                    .map_err(|e| format!("could not read EUTL certificates: {e}"))?;
                if sha256(&buf) != *certs_sha256 {
                    return Err("EUTL certificate section digest mismatch".into());
                }
                Ok(buf)
            }
            CertBacking::Memory(memory) => Ok(memory.clone()),
        }
    }

    pub fn from_parsed(
        lotl_sequence: u64,
        updated_at: i64,
        next_update: Option<i64>,
        territories_total: u16,
        missing_territories: Vec<String>,
        tsls: &[ParsedTsl],
    ) -> Result<Self, String> {
        let mut tsp_names: Vec<String> = Vec::new();
        let mut tsp_map: HashMap<String, u32> = HashMap::new();
        let mut certs: Vec<u8> = Vec::new();
        let mut cert_spans: HashMap<[u8; 32], (u32, u32)> = HashMap::new();
        let mut records: Vec<TrustRecord> = Vec::new();
        for tsl in tsls {
            for service in &tsl.services {
                let tsp_idx = if let Some(&idx) = tsp_map.get(service.tsp_name.as_str()) {
                    idx
                } else {
                    if tsp_names.len() >= MAX_TSP_NAMES {
                        return Err("too many TSP names".into());
                    }
                    let idx = tsp_names.len() as u32;
                    tsp_names.push(service.tsp_name.clone());
                    tsp_map.insert(service.tsp_name.clone(), idx);
                    idx
                };
                for der in &service.certs_der {
                    if der.is_empty() || der.len() > MAX_CERT_DER_BYTES {
                        continue;
                    }
                    let Ok(cert) = x509_cert::Certificate::from_der(der) else {
                        continue;
                    };
                    let cert_sha256 = sha256(der);
                    let spki = cert.tbs_certificate().subject_public_key_info();
                    let spki_der = spki
                        .to_der()
                        .map_err(|e| format!("invalid certificate key: {e}"))?;
                    let spki_sha256 = sha256(&spki_der);
                    let subject_sha256 = qc::name_sha256(cert.tbs_certificate().subject())?;
                    let (cert_offset, cert_len) = if let Some(&span) = cert_spans.get(&cert_sha256)
                    {
                        span
                    } else {
                        if certs.len() + der.len() > MAX_CERTS_BYTES {
                            return Err("EUTL certificate section is too large".into());
                        }
                        let offset = certs.len() as u32;
                        let len = der.len() as u32;
                        certs.extend_from_slice(der);
                        cert_spans.insert(cert_sha256, (offset, len));
                        (offset, len)
                    };
                    if records.len() >= MAX_RECORDS {
                        return Err("too many trust records".into());
                    }
                    let mut slices = service.slices.clone();
                    slices.sort_by_key(|slice| std::cmp::Reverse(slice.start_unix));
                    slices.truncate(MAX_SLICES);
                    records.push(TrustRecord {
                        territory: tsl.territory,
                        tsp_idx,
                        kind: service.kind,
                        cert_sha256,
                        spki_sha256,
                        subject_sha256,
                        cert_offset,
                        cert_len,
                        slices,
                    });
                }
            }
        }
        records.sort_by(|a, b| {
            a.subject_sha256
                .cmp(&b.subject_sha256)
                .then_with(|| a.cert_sha256.cmp(&b.cert_sha256))
                .then_with(|| a.territory.cmp(&b.territory))
                .then_with(|| a.kind.as_u8().cmp(&b.kind.as_u8()))
        });
        let missing_unique: HashSet<String> = missing_territories
            .iter()
            .map(|m| m.to_ascii_uppercase())
            .collect();
        let missing_count = u16::try_from(missing_unique.len()).unwrap_or(u16::MAX);
        let territories_ok = territories_total.saturating_sub(missing_count);
        let meta = EutlMeta {
            lotl_sequence,
            updated_at,
            next_update,
            territories_ok,
            territories_total,
            missing_territories,
            service_count: records.len(),
        };
        Ok(Self {
            meta,
            tsp_names,
            records,
            backing: CertBacking::Memory(certs),
        })
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, String> {
        let index = encode_index(&self.tsp_names, &self.records)?;
        if index.len() > MAX_INDEX_BYTES {
            return Err("EUTL cache index is too large".into());
        }
        let certs = self.read_certs_section()?;
        if certs.len() > MAX_CERTS_BYTES {
            return Err("EUTL certificate section is too large".into());
        }
        let index_sha256 = sha256(&index);
        let certs_sha256 = sha256(&certs);
        let info = HeaderInfo {
            index_len: u32::try_from(index.len()).map_err(|_| "EUTL cache index too large")?,
            index_sha256,
            certs_len: u32::try_from(certs.len())
                .map_err(|_| "EUTL certificate section too large")?,
            certs_sha256,
        };
        let header = encode_header(&self.meta, &info)?;
        let mut out = Vec::with_capacity(header.len() + index.len() + certs.len());
        out.extend_from_slice(&header);
        out.extend_from_slice(&index);
        out.extend_from_slice(&certs);
        Ok(out)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        let mut cursor = std::io::Cursor::new(bytes);
        let (meta, info) = read_header_from(&mut cursor)?;
        let header_len =
            usize::try_from(cursor.position()).map_err(|_| "invalid EUTL cache offset")?;
        let rest = bytes.get(header_len..).ok_or("EUTL cache is truncated")?;
        let index_len = info.index_len as usize;
        let certs_len = info.certs_len as usize;
        let expected = index_len
            .checked_add(certs_len)
            .ok_or("EUTL cache size overflow")?;
        if rest.len() != expected {
            return Err("EUTL cache size mismatch".into());
        }
        let index = &rest[..index_len];
        let certs = &rest[index_len..];
        if sha256(index) != info.index_sha256 {
            return Err("EUTL cache index digest mismatch".into());
        }
        if sha256(certs) != info.certs_sha256 {
            return Err("EUTL certificate section digest mismatch".into());
        }
        let (tsp_names, records) = decode_index(index, info.certs_len)?;
        if records.len() != meta.service_count {
            return Err("EUTL cache record count mismatch".into());
        }
        Ok(Self {
            meta,
            tsp_names,
            records,
            backing: CertBacking::Memory(certs.to_vec()),
        })
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn open_file(path: &Path) -> Result<Self, String> {
        use std::io::Seek;
        let mut file =
            std::fs::File::open(path).map_err(|e| format!("could not open EUTL cache: {e}"))?;
        let (meta, info) = read_header_from(&mut file)?;
        let header_end = file
            .stream_position()
            .map_err(|e| format!("could not read EUTL cache: {e}"))?;
        let base_offset = header_end
            .checked_add(u64::from(info.index_len))
            .ok_or("EUTL cache size overflow")?;
        let expected_size = base_offset
            .checked_add(u64::from(info.certs_len))
            .ok_or("EUTL cache size overflow")?;
        let file_size = file
            .metadata()
            .map_err(|e| format!("could not stat EUTL cache: {e}"))?
            .len();
        if file_size != expected_size {
            return Err("EUTL cache size mismatch".into());
        }
        let mut index = vec![0u8; info.index_len as usize];
        file.read_exact(&mut index)
            .map_err(|e| format!("could not read EUTL cache index: {e}"))?;
        if sha256(&index) != info.index_sha256 {
            return Err("EUTL cache index digest mismatch".into());
        }
        let (tsp_names, records) = decode_index(&index, info.certs_len)?;
        if records.len() != meta.service_count {
            return Err("EUTL cache record count mismatch".into());
        }
        Ok(Self {
            meta,
            tsp_names,
            records,
            backing: CertBacking::File {
                path: path.to_path_buf(),
                base_offset,
                len: info.certs_len,
                certs_sha256: info.certs_sha256,
            },
        })
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn write_file(&self, path: &Path) -> Result<(), String> {
        let bytes = self.to_bytes()?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("could not create EUTL cache directory: {e}"))?;
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(CACHE_FILE);
        let temp = parent.join(format!(
            ".{name}.tmp-{}-{}",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let result = write_atomic(path, &temp, &bytes, &mut options);
        if result.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        result
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn read_meta(path: &Path) -> Result<EutlMeta, String> {
        let mut file =
            std::fs::File::open(path).map_err(|e| format!("could not open EUTL cache: {e}"))?;
        let (meta, _) = read_header_from(&mut file)?;
        Ok(meta)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn load_dir(dir: &Path, trusted_lotl_sha256: Option<&[[u8; 32]]>) -> Result<Self, String> {
        let cache_path = dir.join(CACHE_FILE);
        match std::fs::symlink_metadata(&cache_path) {
            Ok(metadata) => {
                if !metadata.file_type().is_file() {
                    return Err("EUTL cache is not a regular file".into());
                }
                return Self::open_file(&cache_path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("could not stat EUTL cache: {error}")),
        }
        let lotl_path = dir.join("eu-lotl.xml");
        match std::fs::symlink_metadata(&lotl_path) {
            Ok(metadata) if metadata.file_type().is_file() => {}
            Ok(_) => return Err("LOTL is not a regular file".into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err("no EUTL cache or LOTL file in directory".into());
            }
            Err(error) => return Err(format!("could not stat LOTL: {error}")),
        }
        let lotl_bytes = read_regular_bounded(&lotl_path, super::xmldsig::MAX_XML_BYTES)
            .map_err(|e| match e.as_str() {
                "file is too large" => "LOTL is too large".to_string(),
                _ => format!("could not read LOTL: {e}"),
            })?;
        let lotl_xml =
            String::from_utf8(lotl_bytes).map_err(|_| "LOTL is not valid UTF-8".to_string())?;
        let lotl_xml = lotl_xml.strip_prefix('\u{feff}').unwrap_or(&lotl_xml);
        let trusted: &[[u8; 32]] = match trusted_lotl_sha256 {
            Some(trusted) => trusted,
            None => &super::xmldsig::OJEU_2026_LOTL_SHA256[..],
        };
        let lotl = super::parse::parse_lotl(lotl_xml, trusted)?;
        let mut parsed = Vec::new();
        let mut ok_territories: HashSet<[u8; 2]> = HashSet::new();
        let entries =
            std::fs::read_dir(dir).map_err(|e| format!("could not read EUTL directory: {e}"))?;
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if !metadata.file_type().is_file() {
                continue;
            }
            let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let lower = file_name.to_ascii_lowercase();
            if lower == "eu-lotl.xml" || !lower.ends_with(".xml") || lower.contains("pivot") {
                continue;
            }
            if metadata.len() > super::xmldsig::MAX_XML_BYTES as u64 {
                continue;
            }
            let Ok(bytes) = read_regular_bounded(&path, super::xmldsig::MAX_XML_BYTES) else {
                continue;
            };
            let Ok(xml) = String::from_utf8(bytes) else {
                continue;
            };
            let xml = xml.strip_prefix('\u{feff}').unwrap_or(&xml);
            let Some(territory) = super::parse::peek_territory(xml) else {
                continue;
            };
            if ok_territories.contains(&territory) {
                continue;
            }
            let Some(pointer) = lotl
                .pointers
                .iter()
                .find(|pointer| pointer.territory == territory)
            else {
                continue;
            };
            if let Ok(tsl) = super::parse::parse_tsl(xml, Some(territory), &pointer.signer_sha256) {
                ok_territories.insert(territory);
                parsed.push(tsl);
            }
        }
        let mut missing = Vec::new();
        for pointer in &lotl.pointers {
            if !ok_territories.contains(&pointer.territory) {
                missing.push(String::from_utf8_lossy(&pointer.territory).into_owned());
            }
        }
        let total = u16::try_from(lotl.pointers.len()).unwrap_or(u16::MAX);
        Self::from_parsed(
            lotl.sequence,
            lotl.issued_at,
            lotl.next_update,
            total,
            missing,
            &parsed,
        )
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct CacheEntry {
    path: PathBuf,
    len: u64,
    modified: Option<std::time::SystemTime>,
    store: Arc<EutlStore>,
}

#[cfg(not(target_arch = "wasm32"))]
static CACHE: Mutex<Option<CacheEntry>> = Mutex::new(None);
#[cfg(target_arch = "wasm32")]
static CACHE: Mutex<Option<()>> = Mutex::new(None);

pub fn clear_cache() {
    if let Ok(mut slot) = CACHE.lock() {
        *slot = None;
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn cached_open(path: &Path) -> Result<Arc<EutlStore>, String> {
    let metadata =
        std::fs::metadata(path).map_err(|e| format!("could not stat EUTL cache: {e}"))?;
    let len = metadata.len();
    let modified = metadata.modified().ok();
    {
        let slot = CACHE
            .lock()
            .map_err(|_| "EUTL cache lock poisoned".to_string())?;
        if let Some(entry) = slot.as_ref()
            && entry.path.as_path() == path
            && entry.len == len
            && entry.modified == modified
        {
            return Ok(entry.store.clone());
        }
    }
    let store = Arc::new(EutlStore::open_file(path)?);
    let (len, modified) = match std::fs::metadata(path) {
        Ok(metadata) => (metadata.len(), metadata.modified().ok()),
        Err(_) => (len, modified),
    };
    let mut slot = CACHE
        .lock()
        .map_err(|_| "EUTL cache lock poisoned".to_string())?;
    *slot = Some(CacheEntry {
        path: path.to_path_buf(),
        len,
        modified,
        store: store.clone(),
    });
    Ok(store)
}

#[cfg(target_arch = "wasm32")]
pub fn cached_open(_path: &Path) -> Result<Arc<EutlStore>, String> {
    Err("EUTL cache files require a desktop device".into())
}

#[cfg(not(target_arch = "wasm32"))]
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[cfg(not(target_arch = "wasm32"))]
fn write_atomic(
    path: &Path,
    temp: &Path,
    bytes: &[u8],
    options: &mut std::fs::OpenOptions,
) -> Result<(), String> {
    use std::io::Write;
    let mut file = options
        .open(temp)
        .map_err(|e| format!("could not create EUTL cache file: {e}"))?;
    file.write_all(bytes)
        .map_err(|e| format!("could not write EUTL cache: {e}"))?;
    file.sync_all()
        .map_err(|e| format!("could not sync EUTL cache: {e}"))?;
    drop(file);
    std::fs::rename(temp, path).map_err(|e| format!("could not replace EUTL cache: {e}"))?;
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug)]
pub struct RefreshOptions {
    pub lotl_url: String,
    pub trusted_lotl_sha256: Vec<[u8; 32]>,
    pub allow_loopback_http: bool,
    pub timeout: Duration,
    pub max_workers: usize,
    pub cancel: Arc<AtomicBool>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Default for RefreshOptions {
    fn default() -> Self {
        Self {
            lotl_url: DEFAULT_LOTL_URL.to_string(),
            trusted_lotl_sha256: super::xmldsig::OJEU_2026_LOTL_SHA256.to_vec(),
            allow_loopback_http: false,
            timeout: Duration::from_secs(20),
            max_workers: 4,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug)]
pub struct RefreshReport {
    pub meta: EutlMeta,
    pub failed: Vec<(String, String)>,
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn is_forbidden_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => is_forbidden_v4(v4),
        std::net::IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_forbidden_v4(v4);
            }
            let segments = v6.segments();
            if segments[..6] == [0, 0, 0, 0, 0, 0] {
                let v4 = std::net::Ipv4Addr::new(
                    (segments[6] >> 8) as u8,
                    segments[6] as u8,
                    (segments[7] >> 8) as u8,
                    segments[7] as u8,
                );
                return is_forbidden_v4(v4);
            }
            segments == [0, 0, 0, 0, 0, 0, 0, 1]
                || segments == [0; 8]
                || (segments[0] & 0xfe00) == 0xfc00
                || (segments[0] & 0xffc0) == 0xfe80
                || (segments[0] & 0xff00) == 0xff00
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn is_forbidden_v4(v4: std::net::Ipv4Addr) -> bool {
    let o = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_multicast()
        || v4.is_broadcast()
        || o[0] == 0
        || (o[0] == 100 && (o[1] & 0xc0) == 64)
        || (o[0] == 198 && (o[1] & 0xfe) == 18)
        || (o[0] == 192 && o[1] == 0 && o[2] == 2)
        || (o[0] == 198 && o[1] == 51 && o[2] == 100)
        || (o[0] == 203 && o[1] == 0 && o[2] == 113)
        || (o[0] & 0xf0) == 240
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Default)]
pub(crate) struct PublicOnlyResolver {
    inner: ureq::unversioned::resolver::DefaultResolver,
}

#[cfg(not(target_arch = "wasm32"))]
impl ureq::unversioned::resolver::Resolver for PublicOnlyResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: ureq::unversioned::transport::NextTimeout,
    ) -> Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let resolved = <ureq::unversioned::resolver::DefaultResolver as ureq::unversioned::resolver::Resolver>::resolve(
            &self.inner,
            uri,
            config,
            timeout,
        )?;
        let mut out = <PublicOnlyResolver as ureq::unversioned::resolver::Resolver>::empty(self);
        for addr in resolved.iter().copied() {
            if !is_forbidden_ip(addr.ip()) {
                out.push(addr);
            }
        }
        if out.is_empty() {
            return Err(ureq::Error::HostNotFound);
        }
        Ok(out)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn validate_url(
    raw: &str,
    allow_loopback_http: bool,
    previous_scheme: Option<&str>,
) -> Result<url::Url, String> {
    let url = url::Url::parse(raw).map_err(|e| format!("invalid URL: {e}"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("URL must not contain credentials".into());
    }
    let scheme = url.scheme();
    if previous_scheme == Some("https") && scheme == "http" {
        return Err("HTTPS downgrade refused".into());
    }
    let host = url.host().ok_or("URL has no host")?;
    if let url::Host::Domain(domain) = &host {
        let lower = domain.to_ascii_lowercase();
        let is_localhost = lower == "localhost"
            || lower == "localhost."
            || lower.ends_with(".localhost")
            || lower.ends_with(".localhost.");
        if is_localhost && !allow_loopback_http {
            return Err("loopback host is not allowed".into());
        }
    }
    let ip = match &host {
        url::Host::Ipv4(v4) => Some(std::net::IpAddr::V4(*v4)),
        url::Host::Ipv6(v6) => Some(std::net::IpAddr::V6(*v6)),
        url::Host::Domain(_) => None,
    };
    let domain_localhost = matches!(
        &host,
        url::Host::Domain(domain)
            if domain.eq_ignore_ascii_case("localhost") || domain.eq_ignore_ascii_case("localhost.")
    );
    let exact_loopback = domain_localhost
        || matches!(ip, Some(std::net::IpAddr::V4(v4)) if v4.octets() == [127, 0, 0, 1])
        || matches!(ip, Some(std::net::IpAddr::V6(v6)) if v6.segments() == [0, 0, 0, 0, 0, 0, 0, 1]);
    let http_ok = scheme == "http" && allow_loopback_http && exact_loopback;
    if scheme != "https" && !http_ok {
        return Err("only HTTPS URLs are allowed".into());
    }
    if let Some(ip) = ip
        && is_forbidden_ip(ip)
        && !(allow_loopback_http && exact_loopback)
    {
        return Err("private or link-local address refused".into());
    }
    Ok(url)
}

#[cfg(not(target_arch = "wasm32"))]
fn fetch_url(
    agent: &ureq::Agent,
    start: &str,
    allow_loopback_http: bool,
    same_origin_only: bool,
    max_bytes: usize,
    cancel: &AtomicBool,
    budget: Option<(&AtomicUsize, usize)>,
) -> Result<Vec<u8>, String> {
    let mut current = validate_url(start, allow_loopback_http, None)?;
    let start_origin = (
        current.scheme().to_string(),
        current.host_str().map(str::to_string),
        current.port_or_known_default(),
    );
    for hop in 0..=3 {
        if cancel.load(Ordering::SeqCst) {
            return Err("cancelled".into());
        }
        let mut response = agent
            .get(current.as_str())
            .call()
            .map_err(|e| format!("request failed: {e}"))?;
        let status = response.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if hop == 3 {
                return Err("too many redirects".into());
            }
            let location = response
                .headers()
                .get("location")
                .and_then(|value| value.to_str().ok())
                .ok_or("redirect without Location header")?;
            let next_raw = current
                .join(location)
                .map_err(|e| format!("invalid redirect URL: {e}"))?;
            let previous_scheme = current.scheme().to_string();
            let next = validate_url(
                next_raw.as_str(),
                allow_loopback_http,
                Some(&previous_scheme),
            )?;
            if same_origin_only
                && (next.scheme() != start_origin.0.as_str()
                    || next.host_str() != start_origin.1.as_deref()
                    || next.port_or_known_default() != start_origin.2)
            {
                return Err("cross-origin redirect refused".into());
            }
            current = next;
            continue;
        }
        if !(200..300).contains(&status) {
            return Err(format!("unexpected HTTP status {status}"));
        }
        let mut reader = response
            .body_mut()
            .with_config()
            .limit(max_bytes as u64)
            .reader();
        let mut out = Vec::new();
        let mut chunk = [0u8; 16 * 1024];
        loop {
            if cancel.load(Ordering::SeqCst) {
                return Err("cancelled".into());
            }
            let read = reader
                .read(&mut chunk)
                .map_err(|e| format!("response read failed: {e}"))?;
            if read == 0 {
                break;
            }
            if out.len() + read > max_bytes {
                return Err("response exceeds size limit".into());
            }
            if let Some((counter, limit)) = budget {
                let mut used = counter.load(Ordering::Relaxed);
                loop {
                    if used.saturating_add(read) > limit {
                        return Err("download budget exceeded".into());
                    }
                    match counter.compare_exchange_weak(
                        used,
                        used + read,
                        Ordering::SeqCst,
                        Ordering::Relaxed,
                    ) {
                        Ok(_) => break,
                        Err(actual) => used = actual,
                    }
                }
            }
            out.extend_from_slice(&chunk[..read]);
        }
        return Ok(out);
    }
    Err("too many redirects".into())
}

#[cfg(not(target_arch = "wasm32"))]
fn pivot_sort_key(url: &str) -> Option<u64> {
    let name = url.rsplit('/').next().unwrap_or(url);
    let stem = name.strip_suffix(".xml").unwrap_or(name);
    let bytes = stem.as_bytes();
    let mut start = bytes.len();
    while start > 0 && bytes[start - 1].is_ascii_digit() {
        start -= 1;
    }
    if start == bytes.len() {
        None
    } else {
        std::str::from_utf8(&bytes[start..])
            .ok()?
            .parse::<u64>()
            .ok()
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn order_pivots(urls: Vec<String>) -> Vec<String> {
    let mut keyed: Vec<(Option<u64>, String)> = urls
        .into_iter()
        .map(|url| (pivot_sort_key(&url), url))
        .collect();
    if keyed.iter().all(|(key, _)| key.is_some()) {
        keyed.sort_by_key(|(key, _)| *key);
        keyed.into_iter().map(|(_, url)| url).collect()
    } else {
        keyed.reverse();
        keyed.into_iter().map(|(_, url)| url).collect()
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn fetch_pivot_lotl(
    agent: &ureq::Agent,
    opts: &RefreshOptions,
    url: &str,
    trusted: &[[u8; 32]],
    budget: &AtomicUsize,
) -> Result<super::parse::Lotl, String> {
    let bytes = fetch_url(
        agent,
        url,
        opts.allow_loopback_http,
        true,
        super::xmldsig::MAX_XML_BYTES,
        &opts.cancel,
        Some((budget, MAX_PIVOT_TOTAL_BYTES)),
    )?;
    let xml = String::from_utf8(bytes).map_err(|_| "pivot LOTL is not valid UTF-8".to_string())?;
    let xml = xml.strip_prefix('\u{feff}').unwrap_or(&xml);
    super::parse::parse_lotl(xml, trusted)
}

#[cfg(not(target_arch = "wasm32"))]
fn fetch_national_tsl(
    agent: &ureq::Agent,
    opts: &RefreshOptions,
    pointer: &super::parse::TslPointer,
    budget: &AtomicUsize,
) -> Result<ParsedTsl, String> {
    // Some member-state pointers in the EU LOTL still list an http:// URL even though
    // the host serves HTTPS (for example SK with HSTS). Upgrade to HTTPS instead of
    // ever sending cleartext HTTP; the payload is still XMLDSig-verified below.
    let upgraded;
    let url = if !opts.allow_loopback_http
        && let Some(rest) = pointer.url.strip_prefix("http://")
    {
        upgraded = format!("https://{rest}");
        upgraded.as_str()
    } else {
        pointer.url.as_str()
    };
    let bytes = fetch_url(
        agent,
        url,
        opts.allow_loopback_http,
        false,
        MAX_TSL_BYTES,
        &opts.cancel,
        Some((budget, MAX_TOTAL_TSL_BYTES)),
    )?;
    let xml =
        String::from_utf8(bytes).map_err(|_| "trusted list is not valid UTF-8".to_string())?;
    let xml = xml.strip_prefix('\u{feff}').unwrap_or(&xml);
    super::parse::parse_tsl(xml, Some(pointer.territory), &pointer.signer_sha256)
}

#[cfg(not(target_arch = "wasm32"))]
fn is_transient_refresh_error(error: &str) -> bool {
    error.starts_with("request failed:")
        || error.starts_with("response read failed:")
        || error.starts_with("unexpected HTTP status")
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_lotl_with_pivots(
    agent: &ureq::Agent,
    opts: &RefreshOptions,
    lotl_xml: &str,
) -> Result<super::parse::Lotl, String> {
    let trusted = opts.trusted_lotl_sha256.clone();
    match super::parse::parse_lotl(lotl_xml, &trusted) {
        Ok(lotl) => Ok(lotl),
        Err(first_error) => {
            if trusted.is_empty() {
                return Err(first_error);
            }
            let base =
                url::Url::parse(&opts.lotl_url).map_err(|e| format!("invalid LOTL URL: {e}"))?;
            let base_origin = (
                base.scheme(),
                base.host_str(),
                base.port_or_known_default(),
            );
            let mut candidates = Vec::new();
            if let Ok(urls) = super::parse::peek_pivot_urls(lotl_xml) {
                for raw in urls.into_iter().take(16) {
                    let resolved = match url::Url::parse(&raw) {
                        Ok(url) => url,
                        Err(_) => match base.join(&raw) {
                            Ok(url) => url,
                            Err(_) => continue,
                        },
                    };
                    if (
                        resolved.scheme(),
                        resolved.host_str(),
                        resolved.port_or_known_default(),
                    ) != base_origin
                    {
                        continue;
                    }
                    if validate_url(resolved.as_str(), opts.allow_loopback_http, None).is_err() {
                        continue;
                    }
                    candidates.push(resolved.to_string());
                }
            }
            let mut trusted_now = trusted;
            let mut any_pivot = false;
            let mut last_error: Option<String> = None;
            let mut last_pivot_sequence: Option<u64> = None;
            let pivot_budget = AtomicUsize::new(0);
            for url in order_pivots(candidates) {
                if opts.cancel.load(Ordering::SeqCst) {
                    return Err("cancelled".into());
                }
                let result = fetch_pivot_lotl(agent, opts, &url, &trusted_now, &pivot_budget);
                match result {
                    Ok(pivot) => {
                        if let Some(previous) = last_pivot_sequence
                            && pivot.sequence <= previous
                        {
                            last_error = Some("pivot sequence did not increase".into());
                            continue;
                        }
                        last_pivot_sequence = Some(pivot.sequence);
                        any_pivot = true;
                        if !pivot.eu_signer_sha256.is_empty() {
                            trusted_now = pivot.eu_signer_sha256;
                        }
                    }
                    Err(error) => last_error = Some(error),
                }
            }
            if !any_pivot {
                return Err(last_error.unwrap_or(first_error));
            }
            let lotl = super::parse::parse_lotl(lotl_xml, &trusted_now)
                .map_err(|error| format!("LOTL signature invalid: {error}"))?;
            if let Some(previous) = last_pivot_sequence
                && lotl.sequence < previous
            {
                return Err("LOTL sequence is older than its pivot".into());
            }
            Ok(lotl)
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn refresh(cache_dir: &Path, opts: &RefreshOptions) -> Result<RefreshReport, String> {
    if opts.cancel.load(Ordering::SeqCst) {
        return Err("cancelled".into());
    }
    let cache_path = cache_dir.join(CACHE_FILE);
    let old = if cache_path.exists() {
        EutlStore::open_file(&cache_path).ok()
    } else {
        None
    };
    let config = ureq::Agent::config_builder()
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(opts.timeout))
        .build();
    let agent: ureq::Agent = if opts.allow_loopback_http {
        config.into()
    } else {
        ureq::Agent::with_parts(
            config,
            ureq::unversioned::transport::DefaultConnector::default(),
            PublicOnlyResolver::default(),
        )
    };
    let lotl_bytes = fetch_url(
        &agent,
        &opts.lotl_url,
        opts.allow_loopback_http,
        false,
        super::xmldsig::MAX_XML_BYTES,
        &opts.cancel,
        None,
    )?;
    if opts.cancel.load(Ordering::SeqCst) {
        return Err("cancelled".into());
    }
    let lotl_xml =
        String::from_utf8(lotl_bytes).map_err(|_| "LOTL is not valid UTF-8".to_string())?;
    let lotl_xml = lotl_xml.strip_prefix('\u{feff}').unwrap_or(&lotl_xml);
    let lotl = parse_lotl_with_pivots(&agent, opts, lotl_xml)?;
    if let Some(old_store) = old.as_ref()
        && lotl.sequence < old_store.meta.lotl_sequence
    {
        return Err("LOTL sequence rollback refused".into());
    }
    let pointers = &lotl.pointers;
    let worker_count = opts.max_workers.clamp(1, 6).min(pointers.len().max(1));
    let next = AtomicUsize::new(0);
    let budget = AtomicUsize::new(0);
    let results: Mutex<Vec<(usize, Result<ParsedTsl, String>)>> =
        Mutex::new(Vec::with_capacity(pointers.len()));
    if !pointers.is_empty() {
        std::thread::scope(|scope| {
            for _ in 0..worker_count {
                let agent = agent.clone();
                let next = &next;
                let budget = &budget;
                let results = &results;
                scope.spawn(move || {
                    loop {
                        if opts.cancel.load(Ordering::SeqCst) {
                            break;
                        }
                        let index = next.fetch_add(1, Ordering::SeqCst);
                        if index >= pointers.len() {
                            break;
                        }
                        let pointer = &pointers[index];
                        let outcome = fetch_national_tsl(&agent, opts, pointer, budget);
                        if let Ok(mut locked) = results.lock() {
                            locked.push((index, outcome));
                        }
                    }
                });
            }
        });
    }
    if opts.cancel.load(Ordering::SeqCst) {
        return Err("cancelled".into());
    }
    let mut outcomes = results
        .into_inner()
        .map_err(|_| "EUTL worker state poisoned".to_string())?;
    outcomes.sort_by_key(|(index, _)| *index);
    let mut tsls: Vec<ParsedTsl> = Vec::new();
    let mut failed = Vec::new();
    let mut missing = Vec::new();
    let now_unix = i64::try_from(
        crate::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(u64::MAX),
    )
    .unwrap_or(i64::MAX);
    for (index, outcome) in outcomes {
        let pointer = &pointers[index];
        match outcome {
            Ok(tsl) => tsls.push(tsl),
            Err(error) => {
                let code = String::from_utf8_lossy(&pointer.territory).into_owned();
                let can_preserve = is_transient_refresh_error(&error)
                    && old.as_ref().is_some_and(|store| {
                        store
                            .meta()
                            .next_update
                            .is_some_and(|next_update| now_unix <= next_update)
                    });
                failed.push((code.clone(), error));
                let mut preserved_services = Vec::new();
                if can_preserve
                    && let Some(old_store) = old.as_ref()
                {
                    for record in &old_store.records {
                        if record.territory != pointer.territory {
                            continue;
                        }
                        if let Ok(der) = old_store.read_cert_der(record) {
                            preserved_services.push(RawService {
                                territory: record.territory,
                                tsp_name: old_store.tsp_name(record).to_string(),
                                kind: record.kind,
                                certs_der: vec![der],
                                slices: record.slices.clone(),
                            });
                        }
                    }
                }
                if preserved_services.is_empty() {
                    missing.push(code);
                } else {
                    tsls.push(ParsedTsl {
                        territory: pointer.territory,
                        sequence: old
                            .as_ref()
                            .map(|store| store.meta.lotl_sequence)
                            .unwrap_or(lotl.sequence),
                        issued_at: old
                            .as_ref()
                            .map(|store| store.meta.updated_at)
                            .unwrap_or(lotl.issued_at),
                        next_update: old.as_ref().and_then(|store| store.meta.next_update),
                        services: preserved_services,
                    });
                }
            }
        }
    }
    if opts.cancel.load(Ordering::SeqCst) {
        return Err("cancelled".into());
    }
    let total = u16::try_from(pointers.len()).unwrap_or(u16::MAX);
    let store = EutlStore::from_parsed(
        lotl.sequence,
        lotl.issued_at,
        lotl.next_update,
        total,
        missing,
        &tsls,
    )?;
    store.write_file(&cache_path)?;
    clear_cache();
    Ok(RefreshReport {
        meta: store.meta().clone(),
        failed,
    })
}
