//! A song's name, artist and album, from the tags its file carries.

use alloc::string::String;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tags {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
}

impl Tags {
    /// From a Vorbis comment block (FLAC's VORBIS_COMMENT, Ogg's OpusTags
    /// after its 8-byte magic): little-endian lengths, then "NAME=value"s.
    pub fn from_vorbis_comment(data: &[u8]) -> Tags {
        let mut tags = Tags::default();
        let mut at = 0;
        let take = |len: usize, at: &mut usize| -> Option<&[u8]> {
            let part = data.get(*at..at.checked_add(len)?)?;
            *at += len;
            Some(part)
        };
        let read_u32 = |at: &mut usize| -> Option<usize> {
            let bytes = data.get(*at..*at + 4)?;
            *at += 4;
            Some(u32::from_le_bytes(bytes.try_into().ok()?) as usize)
        };
        let Some(vendor) = read_u32(&mut at) else { return tags };
        if take(vendor, &mut at).is_none() {
            return tags;
        }
        let Some(count) = read_u32(&mut at) else { return tags };
        for _ in 0..count.min(1000) {
            let Some(len) = read_u32(&mut at) else { break };
            let Some(comment) = take(len, &mut at) else { break };
            let comment = String::from_utf8_lossy(comment);
            let Some((name, value)) = comment.split_once('=') else { continue };
            let value = Some(String::from(value.trim())).filter(|v| !v.is_empty());
            let slot = match name.to_ascii_uppercase().as_str() {
                "TITLE" => &mut tags.title,
                "ARTIST" => &mut tags.artist,
                "ALBUM" => &mut tags.album,
                _ => continue,
            };
            if slot.is_none() {
                *slot = value;
            }
        }
        tags
    }
}
