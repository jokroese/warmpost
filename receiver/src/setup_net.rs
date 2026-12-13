//! Bounded packets for the single-client setup hotspot; no allocation or secrets.
pub const ADDRESS: [u8; 4] = [192, 168, 4, 1];
pub const CLIENT: [u8; 4] = [192, 168, 4, 2];

pub fn dhcp(request: &[u8], out: &mut [u8; 320]) -> Option<usize> {
    if request.len() < 240 || request[..3] != [1, 1, 6] || request[236..240] != [99, 130, 83, 99] {
        return None;
    }
    let mut kind = 0;
    let mut options = &request[240..];
    while let Some((&tag, rest)) = options.split_first() {
        if tag == 255 {
            break;
        }
        if tag == 0 {
            options = rest;
            continue;
        }
        let (&len, rest) = rest.split_first()?;
        let (value, tail) = rest.split_at_checked(usize::from(len))?;
        match tag {
            53 if value.len() == 1 => kind = value[0],
            54 if value != ADDRESS => return None,
            50 if value != CLIENT => return None,
            _ => {}
        }
        options = tail;
    }
    if kind != 1 && kind != 3 {
        return None;
    }
    out.fill(0);
    out[..3].copy_from_slice(&[2, 1, 6]);
    out[4..8].copy_from_slice(&request[4..8]);
    out[10..12].copy_from_slice(&[0x80, 0]);
    out[16..20].copy_from_slice(&CLIENT);
    out[20..24].copy_from_slice(&ADDRESS);
    out[28..34].copy_from_slice(&request[28..34]);
    out[236..240].copy_from_slice(&[99, 130, 83, 99]);
    let opts = [
        53,
        1,
        if kind == 1 { 2 } else { 5 },
        54,
        4,
        192,
        168,
        4,
        1,
        51,
        4,
        0,
        0,
        2,
        88,
        1,
        4,
        255,
        255,
        255,
        0,
        3,
        4,
        192,
        168,
        4,
        1,
        6,
        4,
        192,
        168,
        4,
        1,
        255,
    ];
    out[240..240 + opts.len()].copy_from_slice(&opts);
    Some(300)
}

pub fn dns(request: &[u8], out: &mut [u8; 512]) -> Option<usize> {
    if request.len() < 17 || request[2] & 0xf8 != 0 || request[4..6] != [0, 1] {
        return None;
    }
    let mut end = 12;
    loop {
        let n = usize::from(*request.get(end)?);
        end += 1;
        if n == 0 {
            break;
        }
        if n > 63 {
            return None;
        }
        end = end.checked_add(n)?;
        if end > request.len() {
            return None;
        }
    }
    let question = request.get(end..end + 4)?;
    let answer = question == [0, 1, 0, 1];
    end += 4;
    if end + 16 > out.len() {
        return None;
    }
    out.fill(0);
    out[..end].copy_from_slice(&request[..end]);
    out[2] = 0x81;
    out[3] = 0x80;
    out[6] = 0;
    out[7] = u8::from(answer);
    out[8..12].fill(0);
    if answer {
        out[end..end + 16]
            .copy_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 0, 0, 4, 192, 168, 4, 1]);
        end += 16;
    }
    Some(end)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dhcp_offer_and_ack_preserve_transaction_and_reject_other_server() {
        let mut request = [0; 260];
        request[..3].copy_from_slice(&[1, 1, 6]);
        request[4..8].copy_from_slice(&[1, 2, 3, 4]);
        request[236..240].copy_from_slice(&[99, 130, 83, 99]);
        request[240..244].copy_from_slice(&[53, 1, 1, 255]);
        let mut out = [0; 320];
        assert_eq!(dhcp(&request, &mut out), Some(300));
        assert_eq!(&out[4..8], &[1, 2, 3, 4]);
        assert_eq!(out[242], 2);
        request[242] = 3;
        assert!(dhcp(&request, &mut out).is_some());
        assert_eq!(out[242], 5);
        request[243..250].copy_from_slice(&[54, 4, 10, 0, 0, 1, 255]);
        assert!(dhcp(&request, &mut out).is_none());
        for n in 0..240 {
            assert!(dhcp(&request[..n], &mut out).is_none());
        }
    }
    #[test]
    fn dns_answers_a_without_reflecting_additional_records() {
        let request = [
            0x12, 0x34, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 1, b'x', 0, 0, 1, 0, 1,
        ];
        let mut out = [0; 512];
        assert_eq!(dns(&request, &mut out), Some(35));
        assert_eq!(&out[31..35], &ADDRESS);
        let mut compressed = request;
        compressed[12] = 0xc0;
        assert!(dns(&compressed, &mut out).is_none());
        for n in 0..request.len() {
            assert!(dns(&request[..n], &mut out).is_none());
        }
    }
}
