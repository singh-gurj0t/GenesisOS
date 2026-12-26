//! Asking a classic device what its reports look like: the Service
//! Discovery Protocol (Core 5.4, volume 3, part B), for one thing only,
//! the report descriptor in its HID service's record.

use alloc::vec::Vec;

use crate::bytes::Reader;
use crate::devices::HID_CLASSIC;

const ERROR: u8 = 0x01;
const ASK: u8 = 0x06;
const ANSWER: u8 = 0x07;

/// The attribute with the descriptors, and the kind that describes reports.
const DESCRIPTORS: u16 = 0x0206;
const REPORT_DESCRIPTOR: u8 = 0x22;

/// The most a device may answer with, and in how many pieces.
const MOST: usize = 16 * 1024;
const MOST_PIECES: u16 = 256;
/// The longest report descriptor taken.
pub const MOST_DESCRIPTOR: usize = 4096;

/// Kinds of data element: sequences and strings.
const SEQUENCE: u8 = 6;
const STRING: u8 = 4;

/// The question, and what's come of its answer so far (it may come in
/// pieces, each asked for).
pub struct Query {
    transaction: u16,
    answer: Vec<u8>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Next {
    /// Ask this for the next piece.
    Ask(Vec<u8>),
    /// The report descriptor.
    Found(Vec<u8>),
    /// It has none, or the answer made no sense.
    Nothing,
}

impl Query {
    /// The query, and its first question.
    pub fn new() -> (Query, Vec<u8>) {
        let query = Query { transaction: 1, answer: Vec::new() };
        let ask = query.ask(&[]);
        (query, ask)
    }

    /// Services with the HID class: their attribute 0x0206. (All of SDP is
    /// most significant byte first.)
    fn ask(&self, continuation: &[u8]) -> Vec<u8> {
        let mut data = Vec::new();
        data.extend_from_slice(&[0x35, 3, 0x19]);
        data.extend_from_slice(&HID_CLASSIC.to_be_bytes());
        data.extend_from_slice(&[0x02, 0x00]); // at most 512 bytes a piece
        data.extend_from_slice(&[0x35, 3, 0x09]);
        data.extend_from_slice(&DESCRIPTORS.to_be_bytes());
        data.push(continuation.len() as u8);
        data.extend_from_slice(continuation);
        let mut packet = Vec::from([ASK]);
        packet.extend_from_slice(&self.transaction.to_be_bytes());
        packet.extend_from_slice(&(data.len() as u16).to_be_bytes());
        packet.extend_from_slice(&data);
        packet
    }

    /// An answer; `None` if it isn't one to this question.
    pub fn received(&mut self, packet: &[u8]) -> Option<Next> {
        let mut r = Reader::new(packet);
        let (code, transaction, length) = (r.u8()?, r.u16_be()?, r.u16_be()?);
        if transaction != self.transaction || !matches!(code, ERROR | ANSWER) {
            return None;
        }
        Some(self.piece(code, length, r).unwrap_or(Next::Nothing))
    }

    fn piece(&mut self, code: u8, length: u16, mut r: Reader) -> Option<Next> {
        if code != ANSWER || r.rest().len() != length as usize {
            return None;
        }
        let count = r.u16_be()?;
        let piece = r.take(count as usize)?;
        let continuation = r.u8()?;
        let continuation = r.take(continuation as usize)?;
        if self.answer.len() + piece.len() > MOST || continuation.len() > 16 || self.transaction > MOST_PIECES {
            return None;
        }
        self.answer.extend_from_slice(piece);
        if continuation.is_empty() {
            return Some(report_descriptor(&self.answer).map_or(Next::Nothing, Next::Found));
        }
        self.transaction += 1;
        Some(Next::Ask(self.ask(continuation)))
    }
}

/// The next data element: its kind, and its contents.
fn element<'a>(r: &mut Reader<'a>) -> Option<(u8, &'a [u8])> {
    let head = r.u8()?;
    let length = match head & 7 {
        // (Kind 0, "nothing", has no contents.)
        0 if head >> 3 == 0 => 0,
        size @ 0..=4 => 1 << size,
        5 => r.u8()? as usize,
        6 => r.u16_be()? as usize,
        _ => r.u32_be()? as usize,
    };
    Some((head >> 3, r.take(length)?))
}

/// The report descriptor in an answer: a sequence of services, each a
/// sequence of attribute numbers and values; the value is a sequence of
/// descriptors, each a sequence of its kind and its bytes.
fn report_descriptor(answer: &[u8]) -> Option<Vec<u8>> {
    let sequence = |r: &mut Reader| element(r).filter(|(kind, _)| *kind == SEQUENCE).map(|(_, contents)| contents.to_vec());
    let services = sequence(&mut Reader::new(answer))?;
    let mut services = Reader::new(&services);
    while let Some((_, service)) = element(&mut services) {
        let mut service = Reader::new(service);
        while let (Some((_, number)), Some((_, value))) = (element(&mut service), element(&mut service)) {
            if number != DESCRIPTORS.to_be_bytes() {
                continue;
            }
            let mut descriptors = Reader::new(value);
            while let Some((_, descriptor)) = element(&mut descriptors) {
                let mut parts = Reader::new(descriptor);
                let (kind, bytes) = (element(&mut parts), element(&mut parts));
                if let (Some((_, [REPORT_DESCRIPTOR])), Some((STRING, bytes))) = (kind, bytes)
                    && !bytes.is_empty()
                    && bytes.len() <= MOST_DESCRIPTOR
                {
                    return Some(bytes.to_vec());
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    /// An answer's lists with descriptor `d` (short enough for one-byte
    /// lengths).
    fn lists(d: &[u8]) -> Vec<u8> {
        let n = d.len() as u8;
        let inner = [&[0x35, n + 6, 0x35, n + 4, 0x08, 0x22, 0x25, n][..], d].concat();
        let service = [&[0x09, 0x02, 0x06][..], &inner].concat();
        let services = [&[0x35, service.len() as u8][..], &service].concat();
        [&[0x35, services.len() as u8][..], &services].concat()
    }

    fn answer(transaction: u16, piece: &[u8], continuation: &[u8]) -> Vec<u8> {
        let data = [&(piece.len() as u16).to_be_bytes()[..], piece, &[continuation.len() as u8], continuation].concat();
        [&[0x07][..], &transaction.to_be_bytes(), &(data.len() as u16).to_be_bytes(), &data].concat()
    }

    #[test]
    fn asks_and_reads() {
        let (mut query, ask) = Query::new();
        assert_eq!(ask, [0x06, 0, 1, 0, 13, 0x35, 3, 0x19, 0x11, 0x24, 0x02, 0x00, 0x35, 3, 0x09, 0x02, 0x06, 0]);
        let all = lists(&[0x05, 0x01, 0x09, 0x06]);
        // In three pieces, each asked for with what the last ended with.
        assert_eq!(query.received(&answer(1, &all[..5], &[0xAA, 1])), Some(Next::Ask([&[0x06, 0, 2, 0, 15][..], &ask[5..17], &[2, 0xAA, 1]].concat())));
        assert!(matches!(query.received(&answer(2, &all[5..9], &[0xAA, 2])), Some(Next::Ask(_))));
        // (An answer to an earlier question is nobody's.)
        assert_eq!(query.received(&answer(2, &all[9..], &[])), None);
        assert_eq!(query.received(&answer(3, &all[9..], &[])), Some(Next::Found(vec![0x05, 0x01, 0x09, 0x06])));
    }

    #[test]
    fn answers_that_make_no_sense() {
        let all = lists(&[1, 2, 3]);
        for cut in 0..all.len() {
            let (mut query, _) = Query::new();
            assert_eq!(query.received(&answer(1, &all[..cut], &[])), Some(Next::Nothing), "{cut}");
        }
        for wrong in [&[0x01, 0, 1, 0, 2, 0, 3][..], &[0x07, 0, 1, 0, 9, 0, 3], &[0x07, 0, 1, 0, 3, 0xFF, 0xFF, 0]] {
            assert_eq!(Query::new().0.received(wrong), Some(Next::Nothing));
        }
        assert_eq!(Query::new().0.received(&[0x07, 0]), None);
        // Lengths of 4 GB; pieces without end.
        assert_eq!(Query::new().0.received(&answer(1, &[0x37, 0xFF, 0xFF, 0xFF, 0xFF, 0], &[])), Some(Next::Nothing));
        let (mut query, _) = Query::new();
        let pieces = (1..).take_while(|&i| matches!(query.received(&answer(i, &[0; 200], &[1])), Some(Next::Ask(_)))).count();
        assert!(pieces <= MOST / 200);
        let (mut query, _) = Query::new();
        let pieces = (1..).take_while(|&i| matches!(query.received(&answer(i, &[], &[1])), Some(Next::Ask(_)))).count();
        assert!(pieces <= MOST_PIECES as usize);
    }
}
