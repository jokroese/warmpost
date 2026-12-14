use embedded_storage::{
    ReadStorage, Storage as ByteStorage,
    nor_flash::{NorFlash, ReadNorFlash},
};
use esp_bootloader_esp_idf::{
    ota::OtaImageState,
    ota_updater::OtaUpdater,
    partitions::{
        AppPartitionSubType, PARTITION_TABLE_MAX_LEN, PartitionType, read_partition_table,
    },
};
use esp_storage::{FlashStorage, FlashStorageError};
use warmpost_receiver::firmware::{SECTOR_BYTES, SLOT_BYTES, Slot};

pub const BOOT_META_OFFSET: u32 = 0xe000;
const BOOT_META_BYTES: usize = 32;
const RELEASE_LABEL: &[u8; 4] = b"WPO1";

pub struct BootEntry {
    pub sequence: u32,
    pub state: OtaImageState,
    pub release: Option<u32>,
}

impl BootEntry {
    fn decode(bytes: &[u8; BOOT_META_BYTES]) -> Option<Self> {
        let sequence = u32::from_le_bytes(bytes[..4].try_into().ok()?);
        if sequence == 0
            || sequence == u32::MAX
            || bytes[28..] != boot_crc(&bytes[..4]).to_le_bytes()
        {
            return None;
        }
        let state =
            OtaImageState::try_from(u32::from_le_bytes(bytes[24..28].try_into().ok()?)).ok()?;
        let release = (&bytes[4..8] == RELEASE_LABEL)
            .then(|| u32::from_le_bytes(bytes[8..12].try_into().unwrap()))
            .filter(|&release| release != 0);
        Some(Self {
            sequence,
            state,
            release,
        })
    }

    pub fn slot(&self) -> Slot {
        if self.sequence % 2 == 1 {
            Slot::A
        } else {
            Slot::B
        }
    }
}

fn boot_crc(bytes: &[u8]) -> u32 {
    // Espressif's OTA-data CRC, which uses the ROM CRC32 with seed 0xffffffff.
    !bytes.iter().fold(0u32, |mut crc, byte| {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = 0u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
        crc
    })
}

// The pinned helper selects using sequence alone and carries over the old
// state byte when reusing a sector. Feed it only bootable entries and make
// the selection write a complete NEW entry, with the CRC programmed last.
struct BootFlash<'a> {
    flash: &'a mut FlashStorage<'static>,
    activation: Option<u32>,
}

impl ReadStorage for BootFlash<'_> {
    type Error = FlashStorageError;

    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Self::Error> {
        ReadStorage::read(self.flash, offset, bytes)?;
        if matches!(offset, BOOT_META_OFFSET | 0xf000)
            && let Ok(raw) = <&mut [u8; BOOT_META_BYTES]>::try_from(bytes)
            && !BootEntry::decode(raw).is_some_and(|entry| {
                !matches!(entry.state, OtaImageState::Invalid | OtaImageState::Aborted)
            })
        {
            raw.fill(0xff);
        }
        Ok(())
    }

    fn capacity(&self) -> usize {
        ReadStorage::capacity(self.flash)
    }
}

impl ByteStorage for BootFlash<'_> {
    fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), Self::Error> {
        if !matches!(offset, BOOT_META_OFFSET | 0xf000) || bytes.len() != BOOT_META_BYTES {
            return Err(FlashStorageError::OutOfBounds);
        }
        let mut entry: [u8; BOOT_META_BYTES] = bytes.try_into().unwrap();
        if let Some(release) = self.activation {
            entry[4..8].copy_from_slice(RELEASE_LABEL);
            entry[8..12].copy_from_slice(&release.to_le_bytes());
            let state = if release == 0 {
                OtaImageState::Valid
            } else {
                OtaImageState::New
            };
            entry[24..28].copy_from_slice(&(state as u32).to_le_bytes());
        }
        self.flash.erase(offset, offset + SECTOR_BYTES)?;
        NorFlash::write(self.flash, offset, &entry[..28])?;
        NorFlash::write(self.flash, offset + 28, &entry[28..])?;
        let mut check = [0; BOOT_META_BYTES];
        ReadNorFlash::read(self.flash, offset, &mut check)?;
        if check == entry {
            Ok(())
        } else {
            Err(FlashStorageError::Other(-1))
        }
    }
}

fn app_slot(subtype: AppPartitionSubType) -> Option<Slot> {
    match subtype {
        AppPartitionSubType::Ota0 => Some(Slot::A),
        AppPartitionSubType::Ota1 => Some(Slot::B),
        _ => None,
    }
}

fn slot_for_type(partition_type: PartitionType) -> Option<Slot> {
    match partition_type {
        PartitionType::App(subtype) => app_slot(subtype),
        _ => None,
    }
}

pub fn boot_state(
    flash: &mut FlashStorage<'static>,
) -> Result<(Slot, [Option<BootEntry>; 2]), &'static str> {
    let mut table_bytes = [0; PARTITION_TABLE_MAX_LEN];
    let table =
        read_partition_table(flash, &mut table_bytes).map_err(|_| "read boot partition table")?;
    let running = table
        .booted_partition()
        .map_err(|_| "read booted slot")?
        .and_then(|partition| slot_for_type(partition.partition_type()))
        .ok_or("receiver is not running from an OTA slot")?;
    let mut entries = [None, None];
    let mut raw = [0; BOOT_META_BYTES];
    for (index, entry) in entries.iter_mut().enumerate() {
        ReadNorFlash::read(
            flash,
            BOOT_META_OFFSET + index as u32 * SECTOR_BYTES,
            &mut raw,
        )
        .map_err(|_| "read boot selection")?;
        *entry = BootEntry::decode(&raw);
    }
    Ok((running, entries))
}

pub fn inactive_slot(
    flash: &mut FlashStorage<'static>,
    running: Slot,
) -> Result<Slot, &'static str> {
    let mut table = [0; PARTITION_TABLE_MAX_LEN];
    let mut flash = BootFlash {
        flash,
        activation: Some(0),
    };
    let mut updater = OtaUpdater::new(&mut flash, &mut table).map_err(|_| "open OTA updater")?;
    let mut selected = updater
        .selected_partition()
        .map_err(|_| "read selected slot")?;
    if selected == AppPartitionSubType::Factory && running == Slot::A {
        // A USB installation starts without OTA-data. Give the running
        // baseline a valid entry so ESP-IDF can roll back the first trial.
        updater
            .ota_data()
            .and_then(|mut data| data.set_current_app_partition(AppPartitionSubType::Ota0))
            .map_err(|_| "register OTA baseline")?;
        selected = updater
            .selected_partition()
            .map_err(|_| "select initial slot")?;
    }
    if app_slot(selected) != Some(running)
        || updater.current_ota_state() != Ok(OtaImageState::Valid)
    {
        return Err("boot selection does not match a confirmed app");
    }
    let (region, subtype) = updater.next_partition().map_err(|_| "read inactive slot")?;
    let next = app_slot(subtype).ok_or("unknown inactive slot")?;
    if next != running.other() || region.partition_size() != SLOT_BYTES as usize {
        return Err("invalid inactive slot");
    }
    Ok(next)
}

pub fn activate(
    flash: &mut FlashStorage<'static>,
    running: Slot,
    target: Slot,
    release: u32,
) -> Result<(), &'static str> {
    if inactive_slot(flash, running)? != target {
        return Err("inactive slot changed");
    }
    let mut table = [0; PARTITION_TABLE_MAX_LEN];
    let mut flash = BootFlash {
        flash,
        activation: Some(release),
    };
    let mut updater = OtaUpdater::new(&mut flash, &mut table).map_err(|_| "open OTA updater")?;
    updater
        .activate_next_partition()
        .map_err(|_| "activate OTA slot")?;
    if app_slot(
        updater
            .selected_partition()
            .map_err(|_| "read selected slot")?,
    ) != Some(target)
        || updater.current_ota_state() != Ok(OtaImageState::New)
    {
        return Err("slot was not activated");
    }
    Ok(())
}

pub fn set_trial_state(
    flash: &mut FlashStorage<'static>,
    running: Slot,
    state: OtaImageState,
) -> Result<(), &'static str> {
    let mut table = [0; PARTITION_TABLE_MAX_LEN];
    let mut flash = BootFlash {
        flash,
        activation: None,
    };
    let mut updater = OtaUpdater::new(&mut flash, &mut table).map_err(|_| "open OTA updater")?;
    if app_slot(
        updater
            .selected_partition()
            .map_err(|_| "read selected slot")?,
    ) != Some(running)
        || !matches!(
            updater.current_ota_state(),
            Ok(OtaImageState::PendingVerify | OtaImageState::New)
        )
    {
        return Err("running slot is not the selected trial");
    }
    updater
        .set_current_ota_state(state)
        .map_err(|_| "change trial state")
}
