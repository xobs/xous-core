use std::collections::HashMap;

pub const REGION_SIZE: usize = 1024 * 1024;
pub const SECTOR_SIZE: usize = 4096;
pub const SECTOR_COUNT: usize = REGION_SIZE / SECTOR_SIZE;
pub const MAX_KEY_LEN: usize = crate::MAX_KEY_LEN;
pub const MAX_VALUE_LEN: usize = crate::MAX_VALUE_LEN;

const HEADER_SIZE: usize = 32;
const COMMIT_OFFSET: usize = 24;
const MAGIC: u32 = 0x3156_4b54; // TKV1, little endian
const COMMITTED: u32 = 0xc001_c0de;
const TOMBSTONE: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreError {
    InvalidKey,
    ValueTooLong,
    Storage,
    Full,
}

pub trait NorFlash {
    fn read(&self, offset: u32, output: &mut [u8]) -> Result<(), StoreError>;
    fn program(&mut self, offset: u32, data: &[u8]) -> Result<(), StoreError>;
    fn erase_sector(&mut self, sector: usize) -> Result<(), StoreError>;
}

#[derive(Clone, Copy, Debug)]
enum Slot {
    Empty,
    Invalid,
    Valid { sequence: u32, tombstone: bool },
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    slot: usize,
    sequence: u32,
    tombstone: bool,
}

struct Record {
    key: Vec<u8>,
    value: Vec<u8>,
    sequence: u32,
    tombstone: bool,
}

pub struct KvStore<F: NorFlash> {
    flash: F,
    slots: [Slot; SECTOR_COUNT],
    entries: HashMap<Vec<u8>, Entry>,
    next_slot: usize,
    next_sequence: u32,
}

impl<F: NorFlash> KvStore<F> {
    pub fn mount(flash: F) -> Result<Self, StoreError> {
        let mut store = Self {
            flash,
            slots: [Slot::Invalid; SECTOR_COUNT],
            entries: HashMap::new(),
            next_slot: 0,
            next_sequence: 1,
        };
        store.scan()?;
        Ok(store)
    }

    pub fn into_inner(self) -> F { self.flash }

    pub fn len(&self) -> usize { self.entries.values().filter(|entry| !entry.tombstone).count() }

    pub fn free_slots(&self) -> usize {
        self.slots.iter().filter(|slot| matches!(slot, Slot::Empty)).count()
    }

    fn scan(&mut self) -> Result<(), StoreError> {
        self.entries.clear();
        let mut newest: Option<(u32, usize)> = None;
        for slot in 0..SECTOR_COUNT {
            let mut header = [0u8; HEADER_SIZE];
            self.read_slot(slot, 0, &mut header)?;
            if header.iter().all(|byte| *byte == 0xff) {
                self.slots[slot] = Slot::Empty;
                continue;
            }
            match self.decode(slot, &header)? {
                Some(record) => {
                    self.slots[slot] = Slot::Valid {
                        sequence: record.sequence,
                        tombstone: record.tombstone,
                    };
                    let replace = self.entries.get(&record.key).is_none_or(|entry| {
                        sequence_is_newer(record.sequence, entry.sequence)
                    });
                    if replace {
                        self.entries.insert(
                            record.key,
                            Entry { slot, sequence: record.sequence, tombstone: record.tombstone },
                        );
                    }
                    if newest.is_none_or(|(sequence, _)| sequence_is_newer(record.sequence, sequence)) {
                        newest = Some((record.sequence, slot));
                    }
                }
                None => self.slots[slot] = Slot::Invalid,
            }
        }
        self.next_sequence = newest.map_or(1, |(sequence, _)| sequence.wrapping_add(1));
        if self.next_sequence == 0 {
            self.next_sequence = 1;
        }
        self.next_slot = newest.map_or(0, |(_, slot)| (slot + 1) % SECTOR_COUNT);
        Ok(())
    }

    fn decode(&self, slot: usize, header: &[u8; HEADER_SIZE]) -> Result<Option<Record>, StoreError> {
        let key_len = u16::from_le_bytes([header[8], header[9]]) as usize;
        let value_len = u16::from_le_bytes([header[10], header[11]]) as usize;
        let flags = le_u32(header, 12);
        let valid = le_u32(header, 0) == MAGIC
            && le_u32(header, COMMIT_OFFSET) == COMMITTED
            && le_u32(header, 20) == crc32(&header[..20])
            && key_len > 0
            && key_len <= MAX_KEY_LEN
            && value_len <= MAX_VALUE_LEN
            && flags & !TOMBSTONE == 0
            && HEADER_SIZE + key_len + value_len <= SECTOR_SIZE;
        if !valid {
            return Ok(None);
        }
        let mut key = vec![0u8; key_len];
        let mut value = vec![0u8; value_len];
        self.read_slot(slot, HEADER_SIZE as u32, &mut key)?;
        self.read_slot(slot, (HEADER_SIZE + key_len) as u32, &mut value)?;
        let mut payload = Vec::with_capacity(key_len + value_len);
        payload.extend_from_slice(&key);
        payload.extend_from_slice(&value);
        if crc32(&payload) != le_u32(header, 16) {
            return Ok(None);
        }
        Ok(Some(Record {
            key,
            value,
            sequence: le_u32(header, 4),
            tombstone: flags & TOMBSTONE != 0,
        }))
    }

    fn read_slot(&self, slot: usize, offset: u32, output: &mut [u8]) -> Result<(), StoreError> {
        self.flash.read(slot as u32 * SECTOR_SIZE as u32 + offset, output)
    }

    fn find_empty(&self) -> Option<usize> {
        (0..SECTOR_COUNT)
            .map(|offset| (self.next_slot + offset) % SECTOR_COUNT)
            .find(|slot| matches!(self.slots[*slot], Slot::Empty))
    }

    fn allocate_slot(&mut self) -> Result<usize, StoreError> {
        if let Some(slot) = self.find_empty() {
            return Ok(slot);
        }
        self.collect_garbage()?;
        self.find_empty().ok_or(StoreError::Full)
    }

    fn append(&mut self, key: &[u8], value: &[u8], tombstone: bool) -> Result<(), StoreError> {
        if key.is_empty() || key.len() > MAX_KEY_LEN {
            return Err(StoreError::InvalidKey);
        }
        if value.len() > MAX_VALUE_LEN {
            return Err(StoreError::ValueTooLong);
        }
        let slot = self.allocate_slot()?;
        let sequence = self.next_sequence;
        let mut record = Vec::with_capacity(HEADER_SIZE + key.len() + value.len() + 1);
        record.resize(HEADER_SIZE, 0xff);
        record[0..4].copy_from_slice(&MAGIC.to_le_bytes());
        record[4..8].copy_from_slice(&sequence.to_le_bytes());
        record[8..10].copy_from_slice(&(key.len() as u16).to_le_bytes());
        record[10..12].copy_from_slice(&(value.len() as u16).to_le_bytes());
        record[12..16].copy_from_slice(&(if tombstone { TOMBSTONE } else { 0 }).to_le_bytes());
        let mut payload = Vec::with_capacity(key.len() + value.len());
        payload.extend_from_slice(key);
        payload.extend_from_slice(value);
        record[16..20].copy_from_slice(&crc32(&payload).to_le_bytes());
        let header_crc = crc32(&record[..20]);
        record[20..24].copy_from_slice(&header_crc.to_le_bytes());
        record.extend_from_slice(&payload);
        while record.len() & 3 != 0 {
            record.push(0xff);
        }

        let base = slot as u32 * SECTOR_SIZE as u32;
        self.flash.program(base, &record)?;
        self.flash.program(base + COMMIT_OFFSET as u32, &COMMITTED.to_le_bytes())?;
        self.slots[slot] = Slot::Valid { sequence, tombstone };
        self.entries.insert(key.to_vec(), Entry { slot, sequence, tombstone });
        self.next_slot = (slot + 1) % SECTOR_COUNT;
        self.next_sequence = sequence.wrapping_add(1);
        if self.next_sequence == 0 {
            self.next_sequence = 1;
        }
        Ok(())
    }

    pub fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        let Some(entry) = self.entries.get(key) else {
            return Ok(None);
        };
        if entry.tombstone {
            return Ok(None);
        }
        let mut header = [0u8; HEADER_SIZE];
        self.read_slot(entry.slot, 0, &mut header)?;
        Ok(self.decode(entry.slot, &header)?.map(|record| record.value))
    }

    pub fn set(&mut self, key: &[u8], value: &[u8]) -> Result<(), StoreError> {
        self.append(key, value, false)
    }

    pub fn delete(&mut self, key: &[u8]) -> Result<(), StoreError> {
        if self.entries.get(key).is_none_or(|entry| entry.tombstone) {
            return Ok(());
        }
        self.append(key, &[], true)
    }

    fn collect_garbage(&mut self) -> Result<(), StoreError> {
        let mut latest = [false; SECTOR_COUNT];
        for entry in self.entries.values() {
            latest[entry.slot] = true;
        }
        let mut reclaim = Vec::new();
        for (slot, state) in self.slots.iter().enumerate() {
            match state {
                Slot::Empty => {}
                Slot::Invalid => reclaim.push((0, slot)),
                Slot::Valid { sequence, tombstone } => {
                    if !latest[slot] || *tombstone {
                        reclaim.push((*sequence, slot));
                    }
                }
            }
        }
        // Invalid and superseded records go first. A latest tombstone is the
        // newest record for its key, so older values cannot resurrect if an
        // erase is interrupted by power loss.
        reclaim.sort_unstable_by_key(|(sequence, slot)| (*sequence, *slot));
        for (_, slot) in reclaim {
            self.flash.erase_sector(slot)?;
            self.slots[slot] = Slot::Empty;
        }
        self.entries.retain(|_, entry| !entry.tombstone);
        Ok(())
    }
}

fn sequence_is_newer(candidate: u32, current: u32) -> bool {
    candidate != current && candidate.wrapping_sub(current) < 0x8000_0000
}

fn le_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in bytes {
        crc ^= *byte as u32;
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (0u32.wrapping_sub(crc & 1)));
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockFlash {
        bytes: Vec<u8>,
        fail_commit: bool,
        program_calls: usize,
    }

    impl MockFlash {
        fn new() -> Self {
            Self { bytes: vec![0xff; REGION_SIZE], fail_commit: false, program_calls: 0 }
        }
    }

    impl NorFlash for MockFlash {
        fn read(&self, offset: u32, output: &mut [u8]) -> Result<(), StoreError> {
            let start = offset as usize;
            output.copy_from_slice(&self.bytes[start..start + output.len()]);
            Ok(())
        }

        fn program(&mut self, offset: u32, data: &[u8]) -> Result<(), StoreError> {
            self.program_calls += 1;
            if self.fail_commit && self.program_calls == 2 {
                return Err(StoreError::Storage);
            }
            let start = offset as usize;
            for (old, new) in self.bytes[start..start + data.len()].iter().zip(data) {
                assert_eq!(*old | *new, *old, "NOR program attempted a 0->1 transition");
            }
            for (old, new) in self.bytes[start..start + data.len()].iter_mut().zip(data) {
                *old &= *new;
            }
            Ok(())
        }

        fn erase_sector(&mut self, sector: usize) -> Result<(), StoreError> {
            let start = sector * SECTOR_SIZE;
            self.bytes[start..start + SECTOR_SIZE].fill(0xff);
            Ok(())
        }
    }

    #[test]
    fn update_delete_and_remount() {
        let mut store = KvStore::mount(MockFlash::new()).unwrap();
        assert_eq!(store.get(b"dc2.auth_key").unwrap(), None);
        store.set(b"dc2.auth_key", &[7; 256]).unwrap();
        assert_eq!(store.get(b"dc2.auth_key").unwrap(), Some(vec![7; 256]));
        store.set(b"dc2.auth_key", &[9; 256]).unwrap();
        assert_eq!(store.get(b"dc2.auth_key").unwrap(), Some(vec![9; 256]));

        let flash = store.into_inner();
        let mut store = KvStore::mount(flash).unwrap();
        assert_eq!(store.get(b"dc2.auth_key").unwrap(), Some(vec![9; 256]));
        store.delete(b"dc2.auth_key").unwrap();
        store.delete(b"dc2.auth_key").unwrap();
        let store = KvStore::mount(store.into_inner()).unwrap();
        assert_eq!(store.get(b"dc2.auth_key").unwrap(), None);
    }

    #[test]
    fn uncommitted_update_is_ignored_and_reclaimed() {
        let mut store = KvStore::mount(MockFlash::new()).unwrap();
        store.set(b"session", b"old").unwrap();
        store.flash.program_calls = 0;
        store.flash.fail_commit = true;
        // Fail exactly the commit-word program. The partial record must be ignored.
        assert_eq!(store.set(b"session", b"new"), Err(StoreError::Storage));
        let mut store = KvStore::mount(store.into_inner()).unwrap();
        assert_eq!(store.get(b"session").unwrap(), Some(b"old".to_vec()));
        store.set(b"session", b"new").unwrap();
        assert_eq!(store.get(b"session").unwrap(), Some(b"new".to_vec()));
    }

    #[test]
    fn garbage_collection_keeps_latest_and_prevents_resurrection() {
        let mut store = KvStore::mount(MockFlash::new()).unwrap();
        store.set(b"deleted", b"old").unwrap();
        store.delete(b"deleted").unwrap();
        for index in 0..(SECTOR_COUNT + 20) {
            store.set(b"counter", format!("{index}").as_bytes()).unwrap();
        }
        assert_eq!(store.get(b"counter").unwrap(), Some(format!("{}", SECTOR_COUNT + 19).into_bytes()));
        assert_eq!(store.get(b"deleted").unwrap(), None);
        assert!(store.free_slots() > 0);
        let store = KvStore::mount(store.into_inner()).unwrap();
        assert_eq!(store.get(b"counter").unwrap(), Some(format!("{}", SECTOR_COUNT + 19).into_bytes()));
        assert_eq!(store.get(b"deleted").unwrap(), None);
    }

    #[test]
    fn corrupt_payload_is_not_returned() {
        let mut store = KvStore::mount(MockFlash::new()).unwrap();
        store.set(b"key", b"value").unwrap();
        let mut flash = store.into_inner();
        flash.bytes[HEADER_SIZE + 4] ^= 1;
        let store = KvStore::mount(flash).unwrap();
        assert_eq!(store.get(b"key").unwrap(), None);
    }
}
