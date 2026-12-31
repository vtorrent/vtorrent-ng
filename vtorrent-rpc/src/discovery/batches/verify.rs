use vtorrent_torrent::metainfo::Metainfo;

pub(super) fn public(raw: &[u8]) -> Option<Metainfo> {
    if raw.len() > 65536 {
        return None;
    }
    let m = Metainfo::from_bytes(&[b"d4:info".as_slice(), raw, b"e"].concat()).ok()?;
    if m.is_private || m.total_size == 0 {
        return None;
    }
    // Exact round trip excludes duplicate keys and extensions the general parser ignores.
    let mut encoded = vec![b'd'];
    if m.single_file {
        encoded.extend(format!("6:lengthi{}e", m.total_size).bytes());
    } else {
        encoded.extend(b"5:filesl");
        for file in &m.files {
            encoded.extend(format!("d6:lengthi{}e4:pathl", file.length).bytes());
            for part in &file.path {
                component(&mut encoded, part)?;
            }
            encoded.extend(b"ee");
        }
        encoded.push(b'e');
    }
    encoded.extend(b"4:name");
    component(&mut encoded, &m.name)?;
    encoded.extend(
        format!(
            "12:piece lengthi{}e6:pieces{}:",
            m.piece_length,
            m.pieces.len() * 20
        )
        .bytes(),
    );
    encoded.extend(m.pieces.as_flattened());
    matches!(raw.strip_prefix(&encoded[..])?, b"e" | b"7:privatei0ee").then_some(m)
}

fn component(out: &mut Vec<u8>, s: &str) -> Option<()> {
    if matches!(s, "" | "." | "..")
        || s.contains(['/', '\\', ':'])
        || s.chars().any(char::is_control)
    {
        return None;
    }
    out.extend(format!("{}:{s}", s.len()).bytes());
    Some(())
}

#[test]
fn only_exact_public_dictionaries() {
    let base = "d6:lengthi1e4:name1:x12:piece lengthi1e6:pieces20:01234567890123456789";
    for suffix in ["e", "7:privatei0ee"] {
        assert!(public(format!("{base}{suffix}").as_bytes()).is_some());
    }
    for suffix in [
        "7:privatei1ee",
        "7:private1:0e",
        "7:privatei2ee",
        "7:privatei1e7:privatei0ee",
        "4:name1:ye",
        "3:url1:xe",
        "ee",
        "e0:",
    ] {
        assert!(
            public(format!("{base}{suffix}").as_bytes()).is_none(),
            "{suffix}"
        );
    }
    let multi = format!(
        "{}e",
        base.replace("6:lengthi1e", "5:filesld6:lengthi1e4:pathl1:aeee")
    );
    assert!(public(multi.as_bytes()).is_some());
    for bad in ["2:..", "1:/", "1:a1:/"] {
        assert!(public(multi.replace("1:a", bad).as_bytes()).is_none());
    }
    assert!(public(multi.replace("1:aee", "1:ae3:url1:xe").as_bytes()).is_none());
    assert!(public(&vec![b'd'; 65537]).is_none());
}
