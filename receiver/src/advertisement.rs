/// The 4777 advertises only a name. Confirm the profile over GATT before printing.
pub fn printer_name(mut data: &[u8]) -> Option<&str> {
    let mut name = "";
    let mut service = false;

    while let Some((&len, rest)) = data.split_first() {
        let Some((field, tail)) = rest.split_at_checked(usize::from(len)) else {
            break;
        };
        match field.split_first() {
            Some((0x08 | 0x09, value)) => name = core::str::from_utf8(value).unwrap_or(""),
            Some((0x02 | 0x03, value)) => {
                service |= value
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .copied()
                    .any(|u| u == [0x30, 0xaf] || u == [0x00, 0xae])
            }
            _ => {}
        }
        data = tail;
    }

    (service || name.starts_with("PD01") || name == "CRAFTS&CO|4777_BLE").then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_only_supported_candidates() {
        assert_eq!(
            printer_name(b"\x02\x01\x06\x13\x09CRAFTS&CO|4777_BLE"),
            Some("CRAFTS&CO|4777_BLE")
        );
        assert_eq!(printer_name(b"\x05\x08PD01"), Some("PD01"));
        assert_eq!(printer_name(&[3, 3, 0x30, 0xaf]), Some(""));
        assert_eq!(printer_name(&[3, 2, 0, 0xae]), Some(""));
        assert_eq!(printer_name(&[3, 3, 0, 0xff]), None);
        assert_eq!(printer_name(b"\x13\x09CRAFTS&CO|4778_BLE"), None);
        assert_eq!(printer_name(b"\x13\x09CRAFTS"), None);
    }
}
