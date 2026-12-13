use embedded_storage::nor_flash::{NorFlash, ReadNorFlash};
use esp_bootloader_esp_idf::partitions::{PARTITION_TABLE_MAX_LEN, read_partition_table};
use esp_storage::FlashStorage;
use warmpost_receiver::{
    delivery::{Key, State},
    journal::{Record, SECTOR_BYTES, SLOT_BYTES, recover},
};

pub const CONFIG_BYTES: usize = 2048;
const CONFIG_HEADER_BYTES: usize = 12;
const CONFIG_HASH_BYTES: usize = 32;

pub struct Storage {
    flash: FlashStorage<'static>,
    offset: u32,
    pub last: Option<(usize, Record)>,
}

impl Storage {
    pub fn open(mut flash: FlashStorage<'static>) -> Result<Self, &'static str> {
        let mut table_bytes = [0; PARTITION_TABLE_MAX_LEN];
        let table =
            read_partition_table(&mut flash, &mut table_bytes).map_err(|_| "partition table")?;
        let mut offset = None;
        for i in 0..table.len() {
            let part = table.get_partition(i).map_err(|_| "partition lookup")?;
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
        Ok(Self {
            flash,
            offset,
            last,
        })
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
