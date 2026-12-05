//! Analyseur Server-Sent Events (spécification WHATWG « EventSource »), indépendant du transport.
//!
//! - lignes terminées par LF, CR ou CRLF (y compris un CRLF coupé entre deux fragments) ;
//! - champs `event`, `data` (multi-lignes, jointes par `\n`), `id` (ignoré s'il contient NUL),
//!   `retry` ignoré, commentaires (`:`) ignorés, un espace après `:` retiré ;
//! - BOM UTF-8 initial ignoré ;
//! - un événement incomplet à la fin du flux est **abandonné** (comme le prévoit la spécification) :
//!   un flux tronqué ne produit jamais un événement partiel ;
//! - lignes bornées (protection mémoire).

use std::collections::VecDeque;
use std::pin::Pin;

use bytes::Bytes;
use futures::{Stream, StreamExt};

use crate::AiError;

/// Longueur maximale d'une ligne ou d'un champ `data` accumulé.
pub const MAX_LINE: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SseEvent {
    /// Type d'événement (`event:`), `None` = « message ».
    pub event: Option<String>,
    pub data: String,
    /// Dernier identifiant connu (`id:`).
    pub id: Option<String>,
}

#[derive(Debug, Default)]
pub struct SseParser {
    line: Vec<u8>,
    pending_cr: bool,
    bom_checked: bool,
    bom_buf: Vec<u8>,
    event: Option<String>,
    data: String,
    has_data: bool,
    last_id: Option<String>,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Ajoute un fragment d'octets et renvoie les événements complets.
    pub fn feed(&mut self, chunk: &[u8]) -> Result<Vec<SseEvent>, AiError> {
        const BOM: &[u8] = b"\xEF\xBB\xBF";
        let mut out = Vec::new();
        let mut start = 0;
        if !self.bom_checked {
            // Le BOM peut lui-même être coupé entre deux fragments.
            while start < chunk.len() && self.bom_buf.len() < 3 {
                self.bom_buf.push(chunk[start]);
                start += 1;
                if !BOM.starts_with(&self.bom_buf) {
                    break;
                }
            }
            if self.bom_buf.len() < 3 && BOM.starts_with(&self.bom_buf) {
                return Ok(out); // pas encore assez d'octets pour décider
            }
            self.bom_checked = true;
            let head = std::mem::take(&mut self.bom_buf);
            if head != BOM {
                self.process(&head, &mut out)?;
            }
        }
        self.process(&chunk[start..], &mut out)?;
        Ok(out)
    }

    fn process(&mut self, bytes: &[u8], out: &mut Vec<SseEvent>) -> Result<(), AiError> {
        for &b in bytes {
            if self.pending_cr {
                self.pending_cr = false;
                if b == b'\n' {
                    continue; // CRLF : la ligne a déjà été traitée au CR.
                }
            }
            match b {
                b'\n' => self.end_line(out)?,
                b'\r' => {
                    self.end_line(out)?;
                    self.pending_cr = true;
                }
                _ => {
                    if self.line.len() >= MAX_LINE {
                        return Err(AiError::Protocol("ligne SSE trop longue".into()));
                    }
                    self.line.push(b);
                }
            }
        }
        Ok(())
    }

    fn end_line(&mut self, out: &mut Vec<SseEvent>) -> Result<(), AiError> {
        let line = std::mem::take(&mut self.line);
        if line.is_empty() {
            self.dispatch(out);
            return Ok(());
        }
        if line[0] == b':' {
            return Ok(()); // commentaire
        }
        let line = String::from_utf8_lossy(&line);
        let (field, value) = match line.find(':') {
            Some(i) => {
                let v = &line[i + 1..];
                (&line[..i], v.strip_prefix(' ').unwrap_or(v))
            }
            None => (&line[..], ""),
        };
        match field {
            "event" => self.event = Some(value.to_string()),
            "data" => {
                if self.data.len() + value.len() + 1 > MAX_LINE {
                    return Err(AiError::Protocol("événement SSE trop volumineux".into()));
                }
                if self.has_data {
                    self.data.push('\n');
                }
                self.data.push_str(value);
                self.has_data = true;
            }
            // Un `id` contenant NUL est ignoré.
            "id" if !value.contains('\0') => self.last_id = Some(value.to_string()),
            _ => {} // `retry` et champs inconnus : ignorés
        }
        Ok(())
    }

    fn dispatch(&mut self, out: &mut Vec<SseEvent>) {
        let event = self.event.take();
        if !self.has_data {
            self.data.clear();
            return;
        }
        self.has_data = false;
        out.push(SseEvent {
            event: event.filter(|e| !e.is_empty()),
            data: std::mem::take(&mut self.data),
            id: self.last_id.clone(),
        });
    }
}

type ByteStream = Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>;

/// Flux d'événements SSE au-dessus d'un flux d'octets (réponse `reqwest`).
pub struct SseStream {
    inner: ByteStream,
    parser: SseParser,
    queue: VecDeque<SseEvent>,
    done: bool,
}

impl SseStream {
    pub fn new(inner: ByteStream) -> Self {
        Self { inner, parser: SseParser::new(), queue: VecDeque::new(), done: false }
    }

    pub fn from_response(resp: reqwest::Response) -> Self {
        Self::new(Box::pin(resp.bytes_stream()))
    }

    /// Prochain événement ; `None` à la fin du flux (un événement incomplet est abandonné).
    pub async fn next_event(&mut self) -> Option<Result<SseEvent, AiError>> {
        loop {
            if let Some(ev) = self.queue.pop_front() {
                return Some(Ok(ev));
            }
            if self.done {
                return None;
            }
            match self.inner.next().await {
                Some(Ok(chunk)) => match self.parser.feed(&chunk) {
                    Ok(evs) => self.queue.extend(evs),
                    Err(e) => {
                        self.done = true;
                        return Some(Err(e));
                    }
                },
                Some(Err(e)) => {
                    self.done = true;
                    return Some(Err(AiError::from(e)));
                }
                None => self.done = true,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_all(chunks: &[&[u8]]) -> Vec<SseEvent> {
        let mut p = SseParser::new();
        let mut out = Vec::new();
        for c in chunks {
            out.extend(p.feed(c).unwrap());
        }
        out
    }

    fn ev(event: Option<&str>, data: &str) -> SseEvent {
        SseEvent { event: event.map(str::to_string), data: data.to_string(), id: None }
    }

    const SAMPLE: &str = "\u{feff}: commentaire\r\nevent: message_start\r\ndata: {\"a\":1}\r\n\r\nevent:delta\ndata:ligne 1\ndata: ligne 2\nretry: 10\n\ndata\n\nid: 7\ndata: x\r\rdata: y\n\n";

    #[test]
    fn full_sample() {
        let evs = parse_all(&[SAMPLE.as_bytes()]);
        assert_eq!(
            evs,
            vec![
                ev(Some("message_start"), "{\"a\":1}"),
                ev(Some("delta"), "ligne 1\nligne 2"),
                ev(None, ""),
                SseEvent { event: None, data: "x".into(), id: Some("7".into()) },
                SseEvent { event: None, data: "y".into(), id: Some("7".into()) },
            ]
        );
    }

    #[test]
    fn every_split_point_gives_same_result() {
        let whole = parse_all(&[SAMPLE.as_bytes()]);
        let bytes = SAMPLE.as_bytes();
        for i in 0..=bytes.len() {
            assert_eq!(parse_all(&[&bytes[..i], &bytes[i..]]), whole, "coupure à {i}");
        }
        // Octet par octet (CRLF et BOM coupés).
        let singles: Vec<&[u8]> = bytes.chunks(1).collect();
        assert_eq!(parse_all(&singles), whole);
    }

    #[test]
    fn incomplete_event_is_dropped_and_event_type_resets() {
        let evs = parse_all(&[b"event: a\n\ndata: 1\n\nevent: b\ndata: partiel"]);
        // `event: a` sans data : rien n'est émis et le type ne fuit pas sur l'événement suivant.
        assert_eq!(evs, vec![ev(None, "1")]);
    }

    #[test]
    fn utf8_split_inside_multibyte_char() {
        let s = "data: déjà vu\n\n".as_bytes();
        let i = s.iter().position(|&b| b >= 0x80).unwrap() + 1;
        assert_eq!(parse_all(&[&s[..i], &s[i..]]), vec![ev(None, "déjà vu")]);
    }

    #[test]
    fn line_limit() {
        let mut p = SseParser::new();
        let big = vec![b'a'; MAX_LINE + 1];
        assert!(p.feed(&big).is_err());
    }

    #[tokio::test]
    async fn stream_wrapper() {
        let chunks: Vec<Result<Bytes, reqwest::Error>> =
            vec![Ok(Bytes::from_static(b"data: 1\n")), Ok(Bytes::from_static(b"\ndata: 2\n\ndata: tronqu"))];
        let mut s = SseStream::new(Box::pin(futures::stream::iter(chunks)));
        assert_eq!(s.next_event().await.unwrap().unwrap().data, "1");
        assert_eq!(s.next_event().await.unwrap().unwrap().data, "2");
        assert!(s.next_event().await.is_none());
        assert!(s.next_event().await.is_none());
    }
}
