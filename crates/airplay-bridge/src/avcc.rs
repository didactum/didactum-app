//! ISO/IEC 14496-15 H.264 AVCC (`AVCDecoderConfigurationRecord` & length-prefixed NALUs)
//! to H.264 Annex-B (`00 00 00 01` start-code) converter.

const ANNEXB_START_CODE_4: [u8; 4] = [0x00, 0x00, 0x00, 0x01];
const ANNEXB_START_CODE_3: [u8; 3] = [0x00, 0x00, 0x01];

pub const NAL_TYPE_IDR: u8 = 5;
pub const NAL_TYPE_SPS: u8 = 7;

/// Parses an ISO/IEC 14496-15 `AVCDecoderConfigurationRecord` into
/// `(nal_len_size, annexb_sps_pps)`.
///
/// Layout:
/// - Byte 0: `configurationVersion == 1`
/// - Byte 1..4: `AVCProfileIndication`, `profile_compatibility`, `AVCLevelIndication`
/// - Byte 4: `lengthSizeMinusOne` in bits `0..=1` -> `nal_len_size = (avcc[4] & 0x03) + 1` (`1..=4`)
/// - Byte 5: `numOfSequenceParameterSets` in bits `0..=4` (`avcc[5] & 0x1F`)
/// - For each SPS: `u16` big-endian length + SPS bytes
/// - Next byte: `numOfPictureParameterSets`
/// - For each PPS: `u16` big-endian length + PPS bytes
///
/// Returns `None` on malformed, wrong-version, truncated, or empty parameter records.
pub fn avcc_config_to_annexb(avcc: &[u8]) -> Option<(usize, Vec<u8>)> {
    if avcc.len() < 7 || avcc[0] != 1 {
        return None;
    }

    let nal_len_size = ((avcc[4] & 0x03) + 1) as usize;
    let num_sps = (avcc[5] & 0x1F) as usize;
    let mut pos = 6usize;
    let mut out = Vec::with_capacity(avcc.len() + (num_sps + 1) * 4);

    for _ in 0..num_sps {
        if pos + 2 > avcc.len() {
            return None;
        }
        let sps_len = u16::from_be_bytes([avcc[pos], avcc[pos + 1]]) as usize;
        pos += 2;
        if sps_len == 0 || pos + sps_len > avcc.len() {
            return None;
        }
        out.extend_from_slice(&ANNEXB_START_CODE_4);
        out.extend_from_slice(&avcc[pos..pos + sps_len]);
        pos += sps_len;
    }

    if pos >= avcc.len() {
        return None;
    }
    let num_pps = avcc[pos] as usize;
    pos += 1;

    for _ in 0..num_pps {
        if pos + 2 > avcc.len() {
            return None;
        }
        let pps_len = u16::from_be_bytes([avcc[pos], avcc[pos + 1]]) as usize;
        pos += 2;
        if pps_len == 0 || pos + pps_len > avcc.len() {
            return None;
        }
        out.extend_from_slice(&ANNEXB_START_CODE_4);
        out.extend_from_slice(&avcc[pos..pos + pps_len]);
        pos += pps_len;
    }

    if out.is_empty() {
        return None;
    }

    Some((nal_len_size, out))
}

/// Converts a sequence of big-endian `nal_len_size`-byte length-prefixed AVCC NAL units
/// into an Annex-B byte stream (`00 00 00 01` + NALU).
///
/// Strict AVCC framing is attempted first so a 4-byte length prefix for a 256..=511 byte NAL
/// (`00 00 01 XX`) is NEVER misclassified as a 3-byte Annex-B start code. Only when strict AVCC
/// parsing does not consume the payload cleanly does an already-Annex-B buffer pass through
/// unchanged. Truncated trailing NALs are stopped safely without panicking while preserving any
/// valid preceding NALs.
pub fn avcc_payload_to_annexb(payload: &[u8], nal_len_size: usize) -> Vec<u8> {
    if payload.is_empty() {
        return Vec::new();
    }
    if !(1..=4).contains(&nal_len_size) {
        return Vec::new();
    }

    let mut out = Vec::with_capacity(payload.len() + 16);
    let mut pos = 0usize;
    let mut exact_avcc = true;
    while pos < payload.len() {
        if pos + nal_len_size > payload.len() {
            exact_avcc = false;
            break;
        }
        let mut nal_len = 0usize;
        for &b in &payload[pos..pos + nal_len_size] {
            nal_len = (nal_len << 8) | usize::from(b);
        }
        pos += nal_len_size;

        if nal_len == 0 {
            continue;
        }
        if pos.checked_add(nal_len).is_none_or(|end| end > payload.len()) {
            exact_avcc = false;
            break;
        }

        out.extend_from_slice(&ANNEXB_START_CODE_4);
        out.extend_from_slice(&payload[pos..pos + nal_len]);
        pos += nal_len;
    }

    if exact_avcc && !out.is_empty() {
        return out;
    }

    if payload.starts_with(&ANNEXB_START_CODE_4) || payload.starts_with(&ANNEXB_START_CODE_3) {
        return payload.to_vec();
    }

    out
}

/// Inspects an Annex-B stream and prepends `sps_pps` whenever the stream contains an IDR slice
/// (NAL type 5) without an accompanying SPS (NAL type 7).
pub fn prepend_sps_pps_if_idr(annexb: Vec<u8>, sps_pps: &[u8]) -> Vec<u8> {
    if sps_pps.is_empty() || annexb.is_empty() {
        return annexb;
    }
    let mut has_idr = false;
    let mut has_sps = false;
    let mut i = 0usize;
    while i + 3 < annexb.len() {
        if annexb[i] == 0x00 && annexb[i + 1] == 0x00 {
            let nal_header_pos = if annexb[i + 2] == 0x01 {
                Some(i + 3)
            } else if annexb[i + 2] == 0x00 && annexb[i + 3] == 0x01 && i + 4 < annexb.len() {
                Some(i + 4)
            } else {
                None
            };
            if let Some(pos) = nal_header_pos {
                let nal_type = annexb[pos] & 0x1F;
                if nal_type == NAL_TYPE_IDR {
                    has_idr = true;
                } else if nal_type == NAL_TYPE_SPS {
                    has_sps = true;
                }
                i = pos + 1;
                continue;
            }
        }
        i += 1;
    }

    if has_idr && !has_sps {
        let mut combined = Vec::with_capacity(sps_pps.len() + annexb.len());
        combined.extend_from_slice(sps_pps);
        combined.extend_from_slice(&annexb);
        combined
    } else {
        annexb
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_avcc_record(nal_len_size: usize, sps_list: &[&[u8]], pps_list: &[&[u8]]) -> Vec<u8> {
        let mut buf = vec![
            0x01,                                   // configurationVersion = 1
            0x64,                                   // AVCProfileIndication (High)
            0x00,                                   // profile_compatibility
            0x28,                                   // AVCLevelIndication (4.0)
            0xFC | ((nal_len_size as u8 - 1) & 0x03), // reserved(6) + lengthSizeMinusOne(2)
            0xE0 | ((sps_list.len() as u8) & 0x1F), // reserved(3) + numOfSPS(5)
        ];
        for sps in sps_list {
            buf.extend_from_slice(&(sps.len() as u16).to_be_bytes());
            buf.extend_from_slice(sps);
        }
        buf.push(pps_list.len() as u8);
        for pps in pps_list {
            buf.extend_from_slice(&(pps.len() as u16).to_be_bytes());
            buf.extend_from_slice(pps);
        }
        buf
    }

    #[test]
    fn avcc_config_extracts_multiple_sps_and_pps_with_4_byte_nal_len() {
        let sps1 = [0x67, 0x64, 0x00, 0x28, 0xAC, 0xD9];
        let sps2 = [0x67, 0x42, 0xC0, 0x1F];
        let pps1 = [0x68, 0xEB, 0xE3, 0xCB, 0x22, 0xC0];
        let pps2 = [0x68, 0xCE, 0x38, 0x80];
        let record = build_avcc_record(4, &[&sps1, &sps2], &[&pps1, &pps2]);

        let (nal_len_size, annexb) = avcc_config_to_annexb(&record).expect("valid AVCC config");
        assert_eq!(nal_len_size, 4);

        let mut expected = Vec::new();
        for nal in [&sps1[..], &sps2[..], &pps1[..], &pps2[..]] {
            expected.extend_from_slice(&ANNEXB_START_CODE_4);
            expected.extend_from_slice(nal);
        }
        assert_eq!(annexb, expected);
    }

    #[test]
    fn avcc_config_supports_2_byte_nal_length_size() {
        let sps = [0x67, 0x42, 0xC0, 0x0A];
        let pps = [0x68, 0xCE, 0x38, 0x80];
        let record = build_avcc_record(2, &[&sps], &[&pps]);

        let (nal_len_size, annexb) = avcc_config_to_annexb(&record).expect("2-byte config");
        assert_eq!(nal_len_size, 2);
        assert!(annexb.starts_with(&[0x00, 0x00, 0x00, 0x01, 0x67]));
        assert!(annexb.ends_with(&pps));
    }

    #[test]
    fn avcc_config_rejects_malformed_wrong_version_and_truncated_inputs() {
        assert_eq!(avcc_config_to_annexb(&[]), None);
        assert_eq!(avcc_config_to_annexb(&[0x01, 0x64, 0x00, 0x28, 0xFF]), None);

        // Wrong configurationVersion (2 instead of 1)
        let mut bad_ver = build_avcc_record(4, &[&[0x67, 0x42]], &[&[0x68, 0xCE]]);
        bad_ver[0] = 2;
        assert_eq!(avcc_config_to_annexb(&bad_ver), None);

        // Truncated inside SPS payload
        let valid = build_avcc_record(4, &[&[0x67, 0x42, 0xC0, 0x0A]], &[&[0x68, 0xCE]]);
        assert_eq!(avcc_config_to_annexb(&valid[..8]), None);
        // Truncated inside PPS payload
        assert_eq!(avcc_config_to_annexb(&valid[..valid.len() - 1]), None);

        // Zero SPS and zero PPS
        let empty_sets = build_avcc_record(4, &[], &[]);
        assert_eq!(avcc_config_to_annexb(&empty_sets), None);
    }

    #[test]
    fn avcc_payload_converts_multi_nal_4_byte_length_prefixed_frame() {
        let sei = [0x06, 0x05, 0x01, 0xAA];
        let idr = [0x65, 0x88, 0x84, 0x00, 0x11, 0x22, 0x33];
        let mut avcc = Vec::new();
        avcc.extend_from_slice(&(sei.len() as u32).to_be_bytes());
        avcc.extend_from_slice(&sei);
        avcc.extend_from_slice(&(idr.len() as u32).to_be_bytes());
        avcc.extend_from_slice(&idr);

        let annexb = avcc_payload_to_annexb(&avcc, 4);
        let mut expected = Vec::new();
        expected.extend_from_slice(&ANNEXB_START_CODE_4);
        expected.extend_from_slice(&sei);
        expected.extend_from_slice(&ANNEXB_START_CODE_4);
        expected.extend_from_slice(&idr);
        assert_eq!(annexb, expected);
    }

    #[test]
    fn avcc_payload_handles_truncated_and_invalid_inputs_safely() {
        // First NAL complete, second NAL claims 500 bytes when only 2 remain.
        let nal1 = [0x41, 0x9A, 0x22, 0x10];
        let mut truncated = Vec::new();
        truncated.extend_from_slice(&(nal1.len() as u32).to_be_bytes());
        truncated.extend_from_slice(&nal1);
        truncated.extend_from_slice(&500u32.to_be_bytes());
        truncated.extend_from_slice(&[0x65, 0x88]);

        let annexb = avcc_payload_to_annexb(&truncated, 4);
        let mut expected = Vec::new();
        expected.extend_from_slice(&ANNEXB_START_CODE_4);
        expected.extend_from_slice(&nal1);
        assert_eq!(annexb, expected);

        // Invalid nal_len_size or empty input produces empty output without panicking.
        assert!(avcc_payload_to_annexb(&[], 4).is_empty());
        assert!(avcc_payload_to_annexb(&[0x00, 0x00, 0x00, 0x02, 0x41, 0x9A], 0).is_empty());
        assert!(avcc_payload_to_annexb(&[0x00, 0x00, 0x00, 0x02, 0x41, 0x9A], 5).is_empty());
    }

    #[test]
    fn avcc_payload_passes_through_existing_annexb_3_and_4_byte_start_codes() {
        let annexb4 = vec![0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x00];
        assert_eq!(avcc_payload_to_annexb(&annexb4, 4), annexb4);

        let annexb3 = vec![0x00, 0x00, 0x01, 0x41, 0x9A, 0x22];
        assert_eq!(avcc_payload_to_annexb(&annexb3, 4), annexb3);
    }

    #[test]
    fn prepend_sps_pps_only_on_idr_without_existing_sps() {
        let sps_pps = vec![
            0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xC0, 0x0A, 0x00, 0x00, 0x00, 0x01, 0x68, 0xCE,
        ];
        // SEI followed by IDR slice (type 5) — should prepend SPS/PPS.
        let sei_plus_idr = vec![
            0x00, 0x00, 0x00, 0x01, 0x06, 0x01, 0x02, 0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84,
        ];
        let with_params = prepend_sps_pps_if_idr(sei_plus_idr.clone(), &sps_pps);
        assert!(with_params.starts_with(&sps_pps));
        assert!(with_params.ends_with(&sei_plus_idr));

        // Already contains SPS + IDR — should NOT duplicate SPS/PPS.
        assert_eq!(prepend_sps_pps_if_idr(with_params.clone(), &sps_pps), with_params);

        // Non-IDR P-frame (type 1) — should NOT prepend SPS/PPS.
        let p_frame = vec![0x00, 0x00, 0x00, 0x01, 0x41, 0x9A, 0x22];
        assert_eq!(prepend_sps_pps_if_idr(p_frame.clone(), &sps_pps), p_frame);
    }

    #[test]
    fn avcc_payload_does_not_misclassify_256_to_511_byte_nals_as_annexb() {
        // Any 4-byte AVCC NAL length in 256..=511 begins with `00 00 01 XX`, which shares a
        // 3-byte prefix with Annex-B (`00 00 01`). Small static-screen P-frames hit this range
        // constantly on AirPlay mirroring and MUST be converted cleanly to 4-byte Annex-B.
        for nal_len in [256usize, 300, 511] {
            let mut nal = vec![0x41u8; nal_len];
            nal[1] = 0x9A;
            nal[nal_len - 1] = 0x80;

            let mut avcc = Vec::with_capacity(4 + nal_len);
            avcc.extend_from_slice(&(nal_len as u32).to_be_bytes());
            avcc.extend_from_slice(&nal);
            assert!(
                avcc.starts_with(&[0x00, 0x00, 0x01]),
                "precondition: length {nal_len} must start with 00 00 01"
            );

            let annexb = avcc_payload_to_annexb(&avcc, 4);
            let mut expected = Vec::with_capacity(4 + nal_len);
            expected.extend_from_slice(&ANNEXB_START_CODE_4);
            expected.extend_from_slice(&nal);
            assert_eq!(annexb, expected, "failed for AVCC NAL length {nal_len}");
        }
    }
}
