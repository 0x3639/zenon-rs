//! Peer IDs written as CIDs (`cid.Decode` of go-cid v0.6.2, which go-libp2p's `peer.Decode` uses).

use zenon_common::encoding::hex::decode_hex;

use super::multiaddr::{base58_decode, decode_digits, take_uvarint};

const LIBP2P_KEY_CODEC: u64 = 0x72;

/// The longest text of a peer ID: the letter of the encoding, and in base16 the version, the codec and
/// a multihash whose length takes one byte.
const MAX_TEXT_LEN: usize = 1 + 2 * (2 + 2 + 127);

const BASE32: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
const BASE36: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";

/// The multihash in the CID `text` of a libp2p key.
pub(super) fn peer_id_of_cid(text: &str) -> Result<Vec<u8>, String> {
    // Base32 may have any number of line ends in it.
    let skipped = |b: &u8| text.starts_with(['b', 'B']) && matches!(b, b'\r' | b'\n');
    let counted = text.bytes().filter(|b| !skipped(b));
    if counted.take(MAX_TEXT_LEN + 1).count() > MAX_TEXT_LEN {
        return Err("invalid cid: cid too long".into());
    }
    let cid = decode_multibase(text).map_err(|e| format!("invalid cid: {e}"))?;
    let mut rest = cid.as_slice();
    let mut number = || take_uvarint(&mut rest).map_err(|e| format!("invalid cid: {}", e.0));
    let version = number()?;
    if version != 1 {
        return Err(format!(
            "invalid cid: invalid cid: expected 1 as the cid version number, got: {version}"
        ));
    }
    let codec = number()?;
    if codec != LIBP2P_KEY_CODEC {
        return Err(format!("has the invalid codec {codec}"));
    }
    Ok(rest.to_vec())
}

/// Reads the encodings that peer IDs are written in: base32 (the default of a CID), base36, base58
/// and base16. The first character names the encoding.
fn decode_multibase(text: &str) -> Result<Vec<u8>, String> {
    let mut chars = text.chars();
    let base = chars.next();
    let text = chars.as_str();
    match base {
        Some(_) if text.is_empty() => Err("cid too short".into()),
        Some('b' | 'B') => decode_base32(text),
        Some('k' | 'K') => decode_digits(&text.to_ascii_lowercase(), BASE36).map_err(|e| e.0),
        Some('z') => base58_decode(text).map_err(|e| e.0),
        Some('f' | 'F') => decode_hex(text).map_err(|e| e.to_string()),
        _ => Err("selected encoding not supported".into()),
    }
}

/// go-base32 without padding: line ends are skipped, and one, three or six characters at the end,
/// which cannot be whole bytes, are dropped.
fn decode_base32(text: &str) -> Result<Vec<u8>, String> {
    let mut values = Vec::new();
    for (i, b) in text.bytes().enumerate() {
        if matches!(b, b'\r' | b'\n') {
            continue;
        }
        match BASE32.iter().position(|&a| a == b.to_ascii_lowercase()) {
            Some(v) => values.push(v as u64),
            None => return Err(format!("illegal base32 data at input byte {i}")),
        }
    }
    let mut out = Vec::with_capacity(values.len() * 5 / 8);
    for chunk in values.chunks(8) {
        let bits = chunk.iter().fold(0, |bits, v| bits << 5 | v) << (5 * (8 - chunk.len()));
        let bytes = match chunk.len() {
            1 | 3 | 6 => 0,
            n => n * 5 / 8,
        };
        out.extend_from_slice(&bits.to_be_bytes()[3..3 + bytes]);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{peer_id_of_cid, MAX_TEXT_LEN};
    use crate::modern::multiaddr::{base58_encode, Multiaddr};
    use crate::modern::noise::ModernPeerId;
    use zenon_common::encoding::hex::encode_hex;

    /// `peer.ToCid(id)` of go-libp2p v0.52.0 in the encodings of go-multibase.
    #[test]
    fn a_peer_id_is_read_from_a_cid() {
        for (id, cids) in [
            (
                "16Uiu2HAmRe2RazMPxYEV1A8Vs7LbVfNVMqBdiw7zgSkBLB3E2vQv",
                [
                    "BAFZAAJIIAIJCCA6A5CY4JT76C3CKVDJZIZK72ENAKSGKWAJIDUUDRSDIZU5BEKCHC4",
                    "F017200250802122103C0E8B1C4CFFE16C4AA8D394655FD11A0548CAB01281D2838C868CD3A12284717",
                    "KZWFWJN5JI4PUUV039R3MHSKM7WD48DOFUGUY0W9G54IJ3XY9DOSUKT37ACCU1J",
                    "bafzaajiiaijcca6a5cy4jt76c3ckvdjzizk72enaksgkwajiduudrsdizu5bekchc4",
                    "f017200250802122103c0e8b1c4cffe16c4aa8d394655fd11a0548cab01281d2838c868cd3a12284717",
                    "kzwfwjn5ji4puuv039r3mhskm7wd48dofuguy0w9g54ij3xy9dosukt37accu1j",
                    "zKPJ7QRXxW7ma8owWUebFcXxwdWVHEjXXucnTuD7DWxfXgWtL83ECMYz",
                ],
            ),
            (
                "12D3KooWD3eckifWpRn9wQpMG9R9hX3sD158z7EqHWmweQAJU5SA",
                [
                    "BAFZAAJAIAEJCAL72GWUZ2OR47OYXXN6B3RKWDMMKRXGKJXZY3RQT5KCZYN7LCM3L",
                    "F01720024080112202FFA35A99D3A3CFBB17BB7C1DC5561B18A8DCCA4DF38DC613EA859C37EB1336B",
                    "K51QZI5UQU5DHDMYB9BD18PYPU2WP5LPV2XNSKFMRQA4LB5KNQRYROTB05E7OR",
                    "bafzaajaiaejcal72gwuz2or47oyxxn6b3rkwdmmkrxgkjxzy3rqt5kczyn7lcm3l",
                    "f01720024080112202ffa35a99d3a3cfbb17bb7c1dc5561b18a8dcca4df38dc613ea859c37eb1336b",
                    "k51qzi5uqu5dhdmyb9bd18pypu2wp5lpv2xnskfmrqa4lb5knqryrotb05e7or",
                    "z5AanNVJCxnJ4fhdT9DsSUYvwjgHpsJ4pn4bueg8bvDe6b1tDj9rmdk",
                ],
            ),
            (
                "QmYyQSo1c1Ym7orWxLYvCrM2EmxFTANf8wXmmE7DWjhx5N",
                [
                    "BAFZBEIE5745RPV2M6TJYUUGYWY4D5EWRQGQQHFNF445HE3OMZPJBX5XQXE",
                    "F017212209DFF3B17D74CF4D38A50D8B6383E92D181A10395A5E73A726DCCCBD21BF6F0B9",
                    "K2K4R8NCS1YOLUQ95UNSD7X2VFHGVE0NCJOGGWQX9VYH3VL8WARRCP15",
                    "bafzbeie5745rpv2m6tjyuugywy4d5ewrqgqqhfnf445he3omzpjbx5xqxe",
                    "f017212209dff3b17d74cf4d38a50d8b6383e92d181a10395a5e73a726dcccbd21bf6f0b9",
                    "k2k4r8ncs1yoluq95unsd7x2vfhgve0ncjoggwqx9vyh3vl8warrcp15",
                    "zdvgqC3jczfCwLUoSyWT8GLc5UZ9aG4RkAg7XAfidRbX9qVj6",
                ],
            ),
        ] {
            for cid in cids {
                let got = cid.parse::<ModernPeerId>().map(|id| id.to_string());
                assert_eq!(got.ok().as_deref(), Some(id), "{cid}");
            }
        }

        let base32 = "bafzaajaiaejcal72gwuz2or47oyxxn6b3rkwdmmkrxgkjxzy3rqt5kczyn7lcm3l";
        let read = |more: &str| format!("{base32}{more}").parse::<ModernPeerId>().is_ok();
        for dropped in ["a", "aaa", "aaaaaa"] {
            assert!(read(dropped), "{dropped}");
        }
        for bytes in ["aa", "aaaa", "aaaaa", "aaaaaaa"] {
            assert!(!read(bytes), "{bytes}");
        }
    }

    /// What go-libp2p's `peer.Decode` makes of line ends: in base32 there may be any number of them,
    /// and nowhere else is there one.
    #[test]
    fn line_ends_in_base32_do_not_count() {
        const ID: &str = "12D3KooWD3eckifWpRn9wQpMG9R9hX3sD158z7EqHWmweQAJU5SA";
        const BASE32: &str = "bafzaajaiaejcal72gwuz2or47oyxxn6b3rkwdmmkrxgkjxzy3rqt5kczyn7lcm3l";
        let with = |at: usize, more: &str| [&BASE32[..at], more, &BASE32[at..]].concat();
        let (many, end) = ("\n".repeat(MAX_TEXT_LEN), BASE32.len());
        let each: String = BASE32.chars().flat_map(|c| [c, '\r', '\n']).collect();
        for (text, read) in [
            (with(1, &many), true),
            (with(30, &"\r".repeat(100_000)).to_uppercase(), true),
            (with(end, &many), true),
            (each, true),
            (with(end, &(many.clone() + "a")), true),
            (with(end, &(many.clone() + "aa")), false),
            (with(0, "\n"), false),
            (with(end, " "), false),
            (format!("b{many}"), false),
            (
                "f01720024080112202ffa35a99d3a3cfbb17bb7c1dc5561b18a8dcca4df38dc613ea859c37eb1336b\n"
                    .into(),
                false,
            ),
            (
                "k51qzi5uqu5dhdmyb9bd18pypu2wp5lpv2xnskfmrqa4lb5knqryrotb05e7or\n".into(),
                false,
            ),
            (
                "z5AanNVJCxnJ4fhdT9DsSUYvwjgHpsJ4pn4bueg8bvDe6b1tDj9rmdk\n".into(),
                false,
            ),
        ] {
            let got = text.parse::<ModernPeerId>().ok().map(|id| id.to_string());
            let (start, _) = text.split_at(30);
            assert_eq!(got.as_deref(), read.then_some(ID), "{start:?}");
            let addr = format!("/ip4/1.2.3.4/tcp/1/p2p/{text}");
            assert_eq!(addr.parse::<Multiaddr>().is_ok(), read, "{start:?}");
        }
    }

    /// go-multiaddr asks no more of a peer ID than that it is an identity or a whole SHA-256 multihash:
    /// what it says of `/p2p/` with an ID of so many bytes, in both forms.
    #[test]
    fn the_length_of_a_peer_id_is_checked_like_go_multiaddr_checks_it() {
        for (code, len, read) in [
            (0x00, 0, true),
            (0x00, 42, true),
            (0x00, 43, true),
            (0x00, 127, true),
            (0x12, 31, false),
            (0x12, 32, true),
            (0x12, 33, false),
        ] {
            let id = [vec![code, len], vec![7; len as usize]].concat();
            let cid = format!("f0172{}", encode_hex(&id));
            for text in [base58_encode(&id), cid] {
                let got = format!("/p2p/{text}").parse::<Multiaddr>();
                assert_eq!(got.is_ok(), read, "{code:#x} {len}: {text}");
            }
        }
    }

    /// go-libp2p's `peer.Decode` refuses these: other codecs and versions, bytes too many or too
    /// few, other multihashes, characters of another alphabet, no known encoding.
    #[test]
    fn a_cid_of_something_else_is_no_peer_id() {
        for text in [
            "bafyaajiiaijcca6a5cy4jt76c3ckvdjzizk72enaksgkwajiduudrsdizu5bekchc4",
            "bajzaajiiaijcca6a5cy4jt76c3ckvdjzizk72enaksgkwajiduudrsdizu5bekchc4",
            "bciqj37z3c7luz5gtrjinrnryh2jndanbaok2lzz2ojw4zs6sdp3pboi",
            "f017200250802122103c0e8b1c4cffe16c4aa8d394655fd11a0548cab01281d2838c868cd3a1228471700",
            "f017200250802122103c0e8b1c4cffe16c4aa8d394655fd11a0548cab01281d2838c868cd3a122847",
            "f0172",
            "f01",
            "f017200",
            "f0172110105",
            "f0172120105",
            "kzwfwjn5ji4puuv039r3mhskm7wd48dofuguy0w9g54ij3xy9dosukt37accu1=",
            "bafzaajiiaijcca6a5cy4jt76c3ckvdjzizk72enaksgkwajiduudrsdizu5bekchc41",
            "zKPJ7QRXxW7ma8owWUebFcXxwdWVHEjXXucnTuD7DWxfXgWtL83ECMYz0",
        ] {
            assert!(text.parse::<ModernPeerId>().is_err(), "{text}");
        }
    }

    /// No peer ID is that long, in whatever encoding, so the text is not even looked at.
    #[test]
    fn a_text_that_is_too_long_is_not_decoded() {
        for base in ["b", "k", "z", "f", "B", "K", "F"] {
            for (len, too_long) in [(MAX_TEXT_LEN, false), (MAX_TEXT_LEN + 1, true)] {
                let text = format!("{base}{}", "a".repeat(len - 1));
                let why = peer_id_of_cid(&text).unwrap_err();
                assert_eq!(why.ends_with("cid too long"), too_long, "{base}: {why}");
            }
            // Only base32 may have line ends in it.
            let why = peer_id_of_cid(&format!("{base}{}", "\n".repeat(MAX_TEXT_LEN))).unwrap_err();
            let counted = !matches!(base, "b" | "B");
            assert_eq!(why.ends_with("cid too long"), counted, "{base}: {why}");
        }
    }

    /// The error texts of go-multiaddr, as they get into the log.
    #[test]
    fn a_bad_peer_id_is_reported_like_go_multiaddr_does() {
        for (id, why) in [
            ("b", "invalid cid: cid too short"),
            ("notbase58!", "invalid cid: selected encoding not supported"),
            ("2g", "invalid cid: selected encoding not supported"),
            (
                "16Uiu2HAmRe2RazMPxYEV1A8Vs7LbVfNVMqBdiw7zgSkBLB3E2vQ0",
                "input isn't valid multihash",
            ),
            (
                "bajzaajiiaijcca6a5cy4jt76c3ckvdjzizk72enaksgkwajiduudrsdizu5bekchc4",
                "invalid cid: invalid cid: expected 1 as the cid version number, got: 2",
            ),
            (
                "bafzaajiiaijcca6a5cy4jt76c3ckvdjzizk72enaksgkwajiduudrsdizu5bekchc41",
                "invalid cid: illegal base32 data at input byte 66",
            ),
        ] {
            let got = format!("/p2p/{id}").parse::<Multiaddr>().unwrap_err().0;
            let want = format!(
                "invalid value \"{id}\" for protocol p2p: failed to parse p2p addr: {id} {why}"
            );
            assert_eq!(got, want);
        }
    }
}
