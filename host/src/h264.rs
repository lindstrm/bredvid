//! Annex-B helpers for encoders that hand us whole access units.

/// The NAL units in an Annex-B buffer, without their start codes.
pub fn nal_units(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new(); // (start code position, payload position)
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            let code_at = if i > 0 && data[i - 1] == 0 { i - 1 } else { i };
            starts.push((code_at, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    starts
        .iter()
        .enumerate()
        .map(|(n, &(_, payload))| {
            let end = starts
                .get(n + 1)
                .map_or(data.len(), |&(code_at, _)| code_at);
            &data[payload..end]
        })
        .filter(|nal| !nal.is_empty())
        .collect()
}

/// Splits an access unit into its SPS/PPS (if any) and everything else, both
/// as Annex-B with 4-byte start codes.
pub fn split_config(au: &[u8]) -> (Option<Vec<u8>>, Vec<u8>) {
    let (mut config, mut rest) = (Vec::new(), Vec::with_capacity(au.len()));
    for nal in nal_units(au) {
        let out = match nal[0] & 0x1f {
            7 | 8 => &mut config, // SPS, PPS
            _ => &mut rest,
        };
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nal);
    }
    ((!config.is_empty()).then_some(config), rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_mixed_start_codes() {
        let au = [
            0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 4, 5, 0,
        ];
        assert_eq!(
            nal_units(&au),
            vec![&[0x67, 1, 2][..], &[0x68, 3], &[0x65, 4, 5, 0]]
        );
    }

    #[test]
    fn config_comes_out_of_keyframes() {
        let au = [
            0, 0, 0, 1, 0x09, 0xf0, 0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2, 0, 0, 1, 0x65, 3,
        ];
        let (config, rest) = split_config(&au);
        assert_eq!(config.unwrap(), [0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2]);
        assert_eq!(rest, [0, 0, 0, 1, 0x09, 0xf0, 0, 0, 0, 1, 0x65, 3]);
    }

    #[test]
    fn p_frames_have_no_config() {
        let (config, rest) = split_config(&[0, 0, 0, 1, 0x41, 9, 9]);
        assert!(config.is_none());
        assert_eq!(rest, [0, 0, 0, 1, 0x41, 9, 9]);
    }
}
