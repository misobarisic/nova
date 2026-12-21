//! Some SRT and WebVTT files keep each line of a two-line subtitle as its own
//! cue with the same timing. libass stacks simultaneous events from the
//! bottom up in file order, so the first line lands under the second and the
//! subtitle reads upside down. Adjacent cues with identical timing are merged
//! here into one cue, lines in file order, before mpv opens the file.
//!
//! The rewrite works on bytes, so legacy single-byte encodings pass through
//! untouched; UTF-16 files and anything that is not SRT or WebVTT are left as
//! they are.

struct Cue<'a> {
    id: Option<&'a [u8]>,
    timing: &'a [u8],
    text: Vec<&'a [u8]>,
}

enum Block<'a> {
    Cue(Cue<'a>),
    Other(Vec<&'a [u8]>),
}

fn trim(line: &[u8]) -> &[u8] {
    let start = line
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(line.len());
    let end = line
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map_or(start, |i| i + 1);
    &line[start..end]
}

fn has_override_tags(text: &[&[u8]]) -> bool {
    text.iter().any(|line| line.windows(2).any(|w| w == b"{\\"))
}

/// The file with stacked cues merged, or `None` when nothing changed.
pub fn merge_stacked_cues(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        return None;
    }
    let (bom, body) = match bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        Some(rest) => (&bytes[..3], rest),
        None => (&bytes[..0], bytes),
    };
    let vtt = body.starts_with(b"WEBVTT");
    let lines: Vec<&[u8]> = body
        .split(|&b| b == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .collect();
    let mut blocks: Vec<Block> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if trim(lines[i]).is_empty() {
            i += 1;
            continue;
        }
        let start = i;
        while i < lines.len() && !trim(lines[i]).is_empty() {
            i += 1;
        }
        let block = &lines[start..i];
        let arrow = block
            .iter()
            .take(2)
            .position(|line| line.windows(3).any(|w| w == b"-->"));
        blocks.push(match arrow {
            Some(at) => Block::Cue(Cue {
                id: (at == 1).then_some(block[0]),
                timing: block[at],
                text: block[at + 1..].to_vec(),
            }),
            None => Block::Other(block.to_vec()),
        });
    }
    if !vtt && blocks.iter().any(|b| matches!(b, Block::Other(_))) {
        // Not a plain SRT: leave it to mpv as it came.
        return None;
    }
    let mut merged: Vec<Block> = Vec::with_capacity(blocks.len());
    let mut changed = false;
    for block in blocks {
        if let (Block::Cue(next), Some(Block::Cue(last))) = (&block, merged.last_mut())
            && trim(next.timing) == trim(last.timing)
            && !next.text.is_empty()
            && !last.text.is_empty()
            && !has_override_tags(&last.text)
            && !has_override_tags(&next.text)
        {
            last.text.extend(next.text.iter().copied());
            changed = true;
            continue;
        }
        merged.push(block);
    }
    if !changed {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(bom);
    let mut index = 0usize;
    for block in &merged {
        match block {
            Block::Other(lines) => {
                for line in lines {
                    out.extend_from_slice(line);
                    out.push(b'\n');
                }
            }
            Block::Cue(cue) => {
                index += 1;
                if vtt {
                    if let Some(id) = cue.id {
                        out.extend_from_slice(id);
                        out.push(b'\n');
                    }
                } else {
                    out.extend_from_slice(index.to_string().as_bytes());
                    out.push(b'\n');
                }
                out.extend_from_slice(cue.timing);
                out.push(b'\n');
                for line in &cue.text {
                    out.extend_from_slice(line);
                    out.push(b'\n');
                }
            }
        }
        out.push(b'\n');
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::merge_stacked_cues;

    #[test]
    fn srt_lines_split_into_cues_merge_in_order() {
        let srt = b"1\r\n00:00:01,000 --> 00:00:03,000\r\nFirst\r\n\r\n2\r\n00:00:01,000 --> 00:00:03,000\r\nSecond\r\n\r\n3\r\n00:00:04,000 --> 00:00:05,000\r\nThird\r\n";
        let out = String::from_utf8(merge_stacked_cues(srt).unwrap()).unwrap();
        assert_eq!(
            out,
            "1\n00:00:01,000 --> 00:00:03,000\nFirst\nSecond\n\n2\n00:00:04,000 --> 00:00:05,000\nThird\n\n"
        );
    }

    #[test]
    fn vtt_keeps_header_and_ids() {
        let vtt = b"WEBVTT\n\nc1\n00:01.000 --> 00:03.000 line:90%\nFirst\n\nc2\n00:01.000 --> 00:03.000 line:90%\nSecond\n";
        let out = String::from_utf8(merge_stacked_cues(vtt).unwrap()).unwrap();
        assert_eq!(
            out,
            "WEBVTT\n\nc1\n00:01.000 --> 00:03.000 line:90%\nFirst\nSecond\n\n"
        );
    }

    #[test]
    fn ordinary_files_and_positioned_cues_are_left_alone() {
        let srt = b"1\n00:00:01,000 --> 00:00:03,000\nOne\nTwo\n\n2\n00:00:03,000 --> 00:00:04,000\nThree\n";
        assert!(merge_stacked_cues(srt).is_none());
        let tagged = b"1\n00:00:01,000 --> 00:00:03,000\n{\\an8}Sign\n\n2\n00:00:01,000 --> 00:00:03,000\nLine\n";
        assert!(merge_stacked_cues(tagged).is_none());
        assert!(merge_stacked_cues(b"[Script Info]\nTitle: x\n").is_none());
    }

    #[test]
    fn legacy_encodings_pass_through_byte_for_byte() {
        let srt = b"1\n00:00:01,000 --> 00:00:03,000\n\xe8a\xb9\n\n2\n00:00:01,000 --> 00:00:03,000\n\x9ea\n";
        let out = merge_stacked_cues(srt).unwrap();
        assert_eq!(
            out,
            b"1\n00:00:01,000 --> 00:00:03,000\n\xe8a\xb9\n\x9ea\n\n"
        );
    }
}
