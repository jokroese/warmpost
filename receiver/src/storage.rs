use embedded_storage::nor_flash::{NorFlash, ReadNorFlash};
use esp_bootloader_esp_idf::partitions::{PARTITION_TABLE_MAX_LEN, read_partition_table};
use esp_storage::FlashStorage;
use warmpost_receiver::{
    delivery::{Key, State},
    firmware::{ATTEMPT_BYTES, Attempt, Phase, SLOT_BYTES as APP_SLOT_BYTES, Slot},
    journal::{Record, SECTOR_BYTES, SLOT_BYTES, recover},
};

pub const CONFIG_BYTES: usize = 2048;
const CONFIG_HEADER_BYTES: usize = 12;
const CONFIG_HASH_BYTES: usize = 32;
const OTA_OFFSET: u32 = 0x3e4000;

pub struct Storage {
    flash: FlashStorage<'static>,
    offset: u32,
    pub last: Option<(usize, Record)>,
    ota_layout: bool,
    ota_attempt: Result<Option<(usize, Attempt)>, &'static str>,
}

impl Storage {
    pub fn open(mut flash: FlashStorage<'static>) -> Result<Self, &'static str> {
        let mut table_bytes = [0; PARTITION_TABLE_MAX_LEN];
        let table =
            read_partition_table(&mut flash, &mut table_bytes).map_err(|_| "partition table")?;
        let mut offset = None;
        let mut ota_parts = [false; 4];
        for i in 0..table.len() {
            let part = table.get_partition(i).map_err(|_| "partition lookup")?;
            match (
                part.raw_type(),
                part.raw_subtype(),
                part.offset(),
                part.len(),
            ) {
                (0, 0x10, start, APP_SLOT_BYTES) if start == Slot::A.offset() => {
                    ota_parts[0] = true
                }
                (0, 0x11, start, APP_SLOT_BYTES) if start == Slot::B.offset() => {
                    ota_parts[1] = true
                }
                (1, 0, crate::ota_flash::BOOT_META_OFFSET, 0x2000) => ota_parts[2] = true,
                (1, 2, OTA_OFFSET, 0x2000) if part.label().starts_with(b"wp_ota\0") => {
                    ota_parts[3] = true
                }
                _ => {}
            }
            if part.raw_type() == 1
                && part.raw_subtype() == 2
                && part.label().starts_with(b"wp_store\0")
                && part.len() == 4 * SECTOR_BYTES
                && part.offset() == 0x3e0000
            {
                offset = Some(part.offset());
            }
        }

        let offset = offset.ok_or("wp_store partition unavailable")?;
        let mut a = [0; SLOT_BYTES];
        let mut b = [0; SLOT_BYTES];
        flash.read(offset, &mut a).map_err(|_| "journal read")?;
        flash
            .read(offset + SECTOR_BYTES, &mut b)
            .map_err(|_| "journal read")?;
        let last = recover(&a, &b).map_err(|_| "corrupt journal")?;
        let ota_layout = table.len() == 5 && ota_parts.into_iter().all(|found| found);
        let ota_attempt = if ota_layout {
            let mut a = [0; ATTEMPT_BYTES];
            let mut b = [0; ATTEMPT_BYTES];
            flash
                .read(OTA_OFFSET, &mut a)
                .and_then(|()| flash.read(OTA_OFFSET + SECTOR_BYTES, &mut b))
                .map_err(|_| "OTA metadata read")
                .and_then(|()| Attempt::recover(&a, &b))
        } else {
            Err("OTA partition layout unavailable")
        };
        Ok(Self {
            flash,
            offset,
            last,
            ota_layout,
            ota_attempt,
        })
    }

    pub fn ota_flash(&mut self) -> Option<&mut FlashStorage<'static>> {
        self.ota_layout.then_some(&mut self.flash)
    }

    pub fn ota_attempt(&self) -> Result<Option<&Attempt>, &'static str> {
        self.ota_attempt
            .as_ref()
            .map(|record| record.as_ref().map(|(_, attempt)| attempt))
            .map_err(|error| *error)
    }

    pub fn save_attempt(&mut self, mut attempt: Attempt) -> Result<(), &'static str> {
        let (slot, generation) = match self.ota_attempt.as_ref().map_err(|error| *error)? {
            Some((slot, previous)) => {
                if attempt.watermark < previous.watermark {
                    return Err("OTA publication watermark would decrease");
                }
                (1 - slot, previous.generation.wrapping_add(1))
            }
            None => (0, 0),
        };
        attempt.generation = generation;
        self.write(OTA_OFFSET + slot as u32 * SECTOR_BYTES, &attempt.encode())?;
        self.ota_attempt = Ok(Some((slot, attempt)));
        Ok(())
    }

    pub fn write_candidate(
        &mut self,
        slot: Slot,
        position: u32,
        content: &[u8],
    ) -> Result<(), &'static str> {
        if !self.downloading(slot) {
            return Err("slot is not the current OTA download");
        }
        let address = slot
            .sector_address(position, content.len())
            .ok_or("invalid OTA sector write")?;
        self.write(address, content)
    }

    pub fn read_candidate(&mut self, slot: Slot, position: u32, content: &mut [u8]) -> bool {
        if !self.downloading(slot)
            || content.len() > APP_SLOT_BYTES as usize
            || position > APP_SLOT_BYTES - content.len() as u32
        {
            return false;
        }
        ReadNorFlash::read(&mut self.flash, slot.offset() + position, content).is_ok()
    }

    fn downloading(&self, slot: Slot) -> bool {
        self.ota_attempt()
            .ok()
            .flatten()
            .is_some_and(|attempt| attempt.slot == slot && attempt.phase == Phase::Downloading)
    }

    pub fn save(&mut self, key: Key, state: State) -> Result<(), &'static str> {
        let (slot, generation) = match self.last {
            Some((slot, record)) => (1 - slot, record.generation.wrapping_add(1)),
            None => (0, 0),
        };
        let address = self.offset + slot as u32 * SECTOR_BYTES;
        let record = Record {
            generation,
            key,
            state,
        };
        self.write(address, &record.encode())?;
        self.last = Some((slot, record));
        Ok(())
    }

    pub fn record(&self) -> Option<Record> {
        self.last.map(|(_, record)| record)
    }

    pub fn load_config(&mut self, content: &mut [u8; CONFIG_BYTES]) -> Option<usize> {
        self.load_document(2, content)
    }
    pub fn load_setup(&mut self, content: &mut [u8; CONFIG_BYTES]) -> Option<usize> {
        self.load_document(3, content)
    }
    fn load_document(&mut self, sector: u32, content: &mut [u8; CONFIG_BYTES]) -> Option<usize> {
        let address = self.offset + sector * SECTOR_BYTES;
        let mut header = [0; CONFIG_HEADER_BYTES];
        let mut digest = [0; CONFIG_HASH_BYTES];
        self.flash.read(address, &mut header).ok()?;
        if &header[..8] != b"WPC1\0\0\0\0" {
            return None;
        }
        let len = u32::from_le_bytes(header[8..12].try_into().ok()?) as usize;
        let align_len = len.checked_add(3)? & !3;
        let stored = content.get_mut(..align_len)?;
        self.flash
            .read(address + CONFIG_HEADER_BYTES as u32, stored)
            .ok()?;
        self.flash
            .read(
                address + (CONFIG_HEADER_BYTES + align_len) as u32,
                &mut digest,
            )
            .ok()?;
        use sha2::{Digest, Sha256};
        (Sha256::digest(&stored[..len])[..] == digest).then_some(len)
    }

    pub fn save_config(&mut self, content: &[u8]) -> Result<(), &'static str> {
        self.save_document(2, content)
    }
    pub fn save_setup(&mut self, content: &[u8]) -> Result<(), &'static str> {
        self.save_document(3, content)
    }
    fn save_document(&mut self, sector: u32, content: &[u8]) -> Result<(), &'static str> {
        if content.len() > CONFIG_BYTES {
            return Err("configuration too large");
        }
        use sha2::{Digest, Sha256};
        let align_len = (content.len() + 3) & !3;
        let mut bytes = [0; CONFIG_HEADER_BYTES + CONFIG_BYTES + CONFIG_HASH_BYTES];
        bytes[..4].copy_from_slice(b"WPC1");
        bytes[8..12].copy_from_slice(&(content.len() as u32).to_le_bytes());
        bytes[12..12 + content.len()].copy_from_slice(content);
        bytes[12 + align_len..12 + align_len + CONFIG_HASH_BYTES]
            .copy_from_slice(&Sha256::digest(content));
        self.write(
            self.offset + sector * SECTOR_BYTES,
            &bytes[..12 + align_len + CONFIG_HASH_BYTES],
        )
    }

    fn write(&mut self, address: u32, bytes: &[u8]) -> Result<(), &'static str> {
        self.flash
            .erase(address, address + SECTOR_BYTES)
            .map_err(|_| "flash erase")?;
        self.flash
            .write(address, bytes)
            .map_err(|_| "flash write")?;
        let mut check = [0; 128];
        for (index, chunk) in bytes.chunks(check.len()).enumerate() {
            let offset = address + (index * check.len()) as u32;
            self.flash
                .read(offset, &mut check[..chunk.len()])
                .map_err(|_| "flash verify read")?;
            if chunk != &check[..chunk.len()] {
                return Err("flash verify mismatch");
            }
        }
        Ok(())
    }
}
