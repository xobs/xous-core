use num_traits::FromPrimitive;
use spinor::{TELEGRAM_KV_LEN, TELEGRAM_KV_LEN as REGION_LEN, TELEGRAM_KV_LOC};
use telegram_kv::store::{KvStore, NorFlash, StoreError, SECTOR_SIZE};
use telegram_kv::{KvError, KvRequest, Opcode, MAX_KEY_LEN, MAX_VALUE_LEN};
use xous::MemoryFlags;
use xous_ipc::Buffer;

const FLASH_XIP_BASE: usize = 0x4000_0000;

struct SpinorFlash {
    spinor: spinor::Spinor,
    region: xous::MemoryRange,
}

impl SpinorFlash {
    fn new() -> Result<Self, StoreError> {
        let xns = xous_names::XousNames::new().map_err(|_| StoreError::Storage)?;
        let spinor = spinor::Spinor::new(&xns).map_err(|_| StoreError::Storage)?;
        let region = xous::syscall::map_memory(
            xous::MemoryAddress::new(FLASH_XIP_BASE + TELEGRAM_KV_LOC as usize),
            None,
            TELEGRAM_KV_LEN as usize,
            MemoryFlags::R | MemoryFlags::RESERVE,
        )
        .map_err(|_| StoreError::Storage)?;
        Ok(Self { spinor, region })
    }

    fn sector_bytes(&self, sector: usize) -> &[u8] {
        let bytes = unsafe { self.region.as_slice::<u8>() };
        let start = sector * SECTOR_SIZE;
        &bytes[start..start + SECTOR_SIZE]
    }
}

impl NorFlash for SpinorFlash {
    fn read(&self, offset: u32, output: &mut [u8]) -> Result<(), StoreError> {
        let bytes = unsafe { self.region.as_slice::<u8>() };
        let start = offset as usize;
        let end = start.checked_add(output.len()).ok_or(StoreError::Storage)?;
        if end > REGION_LEN as usize {
            return Err(StoreError::Storage);
        }
        output.copy_from_slice(&bytes[start..end]);
        Ok(())
    }

    fn program(&mut self, offset: u32, data: &[u8]) -> Result<(), StoreError> {
        let sector = offset as usize / SECTOR_SIZE;
        let sector_base = TELEGRAM_KV_LOC + sector as u32 * SECTOR_SIZE as u32;
        let patch_index = offset as usize % SECTOR_SIZE;
        if patch_index + data.len() > SECTOR_SIZE || patch_index & 3 != 0 || data.len() & 3 != 0 {
            return Err(StoreError::Storage);
        }
        self.spinor
            .patch(self.sector_bytes(sector), sector_base, data, patch_index as u32)
            .map_err(|_| StoreError::Storage)
    }

    fn erase_sector(&mut self, sector: usize) -> Result<(), StoreError> {
        let blank = [0xffu8; SECTOR_SIZE];
        let sector_base = TELEGRAM_KV_LOC + sector as u32 * SECTOR_SIZE as u32;
        self.spinor.patch(self.sector_bytes(sector), sector_base, &blank, 0).map_err(|_| StoreError::Storage)
    }
}

fn map_error(error: StoreError) -> KvError {
    match error {
        StoreError::InvalidKey => KvError::InvalidKey,
        StoreError::ValueTooLong => KvError::ValueTooLong,
        StoreError::Full => KvError::Full,
        StoreError::Storage => KvError::Storage,
    }
}

fn request_key(request: &KvRequest) -> Result<&[u8], KvError> {
    let len = request.key_len as usize;
    if len == 0 || len > MAX_KEY_LEN {
        return Err(KvError::InvalidKey);
    }
    Ok(&request.key[..len])
}

fn main() -> ! {
    log_server::init_wait().unwrap();
    log::set_max_level(log::LevelFilter::Info);
    log::info!("Telegram KV mounting 1 MiB at flash {:08x}", TELEGRAM_KV_LOC);

    let flash = SpinorFlash::new().expect("cannot map Telegram KV flash");
    let mut store = KvStore::mount(flash).expect("cannot mount Telegram KV store");
    log::info!("Telegram KV mounted: {} keys, {} free slots", store.len(), store.free_slots());

    let xns = xous_names::XousNames::new().unwrap();
    let sid = xns.register_name(telegram_kv::SERVER_NAME, Some(1)).expect("cannot register Telegram KV server");
    loop {
        let mut msg = xous::receive_message(sid).unwrap();
        let opcode = FromPrimitive::from_usize(msg.body.id());
        let mut buffer = unsafe { Buffer::from_memory_message_mut(msg.body.memory_message_mut().unwrap()) };
        let mut request = buffer.to_original::<KvRequest, _>().unwrap();
        let result = (|| {
            let key = request_key(&request)?.to_vec();
            match opcode {
                Some(Opcode::Get) => match store.get(&key).map_err(map_error)? {
                    Some(value) => {
                        if value.len() > MAX_VALUE_LEN {
                            return Err(KvError::Corrupt);
                        }
                        request.value[..value.len()].copy_from_slice(&value);
                        request.value_len = value.len() as u32;
                        Ok(())
                    }
                    None => Err(KvError::NotFound),
                },
                Some(Opcode::Set) => {
                    let len = request.value_len as usize;
                    if len > MAX_VALUE_LEN {
                        return Err(KvError::ValueTooLong);
                    }
                    let value = request.value[..len].to_vec();
                    store.set(&key, &value).map_err(map_error)
                }
                Some(Opcode::Delete) => store.delete(&key).map_err(map_error),
                None => Err(KvError::IpcError),
            }
        })();
        request.result = Some(match result {
            Ok(()) => KvError::NoError,
            Err(error) => error,
        });
        buffer.replace(request).unwrap();
    }
}
