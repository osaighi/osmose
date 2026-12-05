//! Historique des conversations (en mémoire uniquement).
//!
//! L'historique est coupé aux frontières de tours utilisateur : il commence toujours par un
//! message utilisateur textuel (jamais par un résultat d'outil orphelin ni par une réponse).

use std::collections::HashMap;

use osmose_ai::types::{Block, Message, Role};

/// Identifiant de conversation acceptable (`[A-Za-z0-9._-]{1,64}`).
pub fn valid_conversation_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

/// Début d'un tour utilisateur : message utilisateur avec du texte et sans résultat d'outil.
pub fn is_user_turn_start(m: &Message) -> bool {
    m.role == Role::User
        && m.blocks.iter().any(|b| matches!(b, Block::Text { .. }))
        && !m.blocks.iter().any(|b| matches!(b, Block::ToolResult { .. }))
}

/// Ramène `messages` à `max` messages au plus en retirant des tours complets les plus anciens.
/// Si le dernier tour dépasse à lui seul `max`, il est conservé entier (un tour est borné par
/// `osmose_ai::agent::MAX_STEPS`).
pub fn trim(messages: &mut Vec<Message>, max: usize) {
    if messages.len() <= max {
        return;
    }
    let boundaries: Vec<usize> = (1..messages.len()).filter(|&i| is_user_turn_start(&messages[i])).collect();
    let cut = boundaries.iter().copied().find(|&i| messages.len() - i <= max).or_else(|| boundaries.last().copied());
    if let Some(i) = cut {
        messages.drain(..i);
    }
}

#[derive(Debug, Default, Clone)]
pub struct Conversation {
    pub messages: Vec<Message>,
    /// Identifiant de session du fournisseur à boucle externe (Claude Code `--resume`).
    pub external_session: Option<String>,
    last_used: u64,
}

/// Ensemble borné de conversations (la moins récemment utilisée est oubliée).
#[derive(Debug)]
pub struct Conversations {
    map: HashMap<String, Conversation>,
    max_messages: usize,
    max_conversations: usize,
    clock: u64,
}

impl Conversations {
    pub fn new(max_messages: usize, max_conversations: usize) -> Self {
        Self { map: HashMap::new(), max_messages, max_conversations: max_conversations.max(1), clock: 0 }
    }

    /// Copie de l'historique et de la session externe.
    pub fn snapshot(&self, id: &str) -> (Vec<Message>, Option<String>) {
        self.map.get(id).map(|c| (c.messages.clone(), c.external_session.clone())).unwrap_or_default()
    }

    /// Ajoute les messages d'un tour terminé puis coupe l'historique.
    pub fn append(&mut self, id: &str, messages: Vec<Message>, external_session: Option<Option<String>>) {
        self.clock += 1;
        let clock = self.clock;
        if !self.map.contains_key(id)
            && self.map.len() >= self.max_conversations
            && let Some(oldest) = self.map.iter().min_by_key(|(_, c)| c.last_used).map(|(k, _)| k.clone())
        {
            self.map.remove(&oldest);
        }
        let conv = self.map.entry(id.to_string()).or_default();
        conv.messages.extend(messages);
        trim(&mut conv.messages, self.max_messages);
        if let Some(s) = external_session {
            conv.external_session = s;
        }
        conv.last_used = clock;
    }

    pub fn reset(&mut self, id: &str) {
        self.map.remove(id);
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn assistant(text: &str) -> Message {
        Message { role: Role::Assistant, blocks: vec![Block::Text { text: text.into() }] }
    }
    fn tool_call(id: &str) -> Message {
        Message {
            role: Role::Assistant,
            blocks: vec![Block::ToolCall { id: id.into(), name: "system_info".into(), arguments: json!({}) }],
        }
    }
    fn tool_result(id: &str) -> Message {
        Message {
            role: Role::User,
            blocks: vec![Block::ToolResult { call_id: id.into(), content: "{}".into(), is_error: false }],
        }
    }

    /// Un tour = question, (appel, résultat) × `tools`, réponse.
    fn turn(n: usize, tools: usize) -> Vec<Message> {
        let mut v = vec![Message::user_text(format!("question {n}"))];
        for t in 0..tools {
            let id = format!("c{n}-{t}");
            v.push(tool_call(&id));
            v.push(tool_result(&id));
        }
        v.push(assistant(&format!("réponse {n}")));
        v
    }

    #[test]
    fn trims_at_user_turn_boundaries() {
        let mut msgs = Vec::new();
        for n in 0..12 {
            msgs.extend(turn(n, n % 3)); // tours de 2, 4 ou 6 messages
        }
        let total = msgs.len();
        assert!(total > 40);
        trim(&mut msgs, 40);
        assert!(msgs.len() <= 40, "{} messages", msgs.len());
        assert!(is_user_turn_start(&msgs[0]), "commence par une question");
        assert_eq!(msgs.last().unwrap().text(), "réponse 11");
        // Chaque appel d'outil restant a son résultat.
        for (i, m) in msgs.iter().enumerate() {
            for (id, _, _) in m.tool_calls() {
                let next = &msgs[i + 1];
                assert!(next.blocks.iter().any(|b| matches!(b, Block::ToolResult { call_id, .. } if call_id == id)));
            }
        }
        // On garde le maximum de tours complets possible.
        let first = msgs[0].text();
        let n: usize = first.trim_start_matches("question ").parse().unwrap();
        let mut longer = Vec::new();
        for k in (n - 1)..12 {
            longer.extend(turn(k, k % 3));
        }
        assert!(longer.len() > 40, "le tour précédent n'aurait pas tenu");
    }

    #[test]
    fn huge_single_turn_is_kept_whole() {
        let mut msgs = turn(0, 1);
        msgs.extend(turn(1, 25)); // 52 messages à lui seul
        trim(&mut msgs, 40);
        assert_eq!(msgs.len(), 52);
        assert_eq!(msgs[0].text(), "question 1");
        // Sans frontière exploitable, rien n'est coupé.
        let mut one = turn(0, 25);
        trim(&mut one, 40);
        assert_eq!(one.len(), 52);
    }

    #[test]
    fn conversations_are_bounded_and_resettable() {
        let mut c = Conversations::new(40, 2);
        c.append("a", turn(0, 0), Some(Some("sess-a".into())));
        c.append("b", turn(0, 0), None);
        c.append("a", turn(1, 0), None);
        c.append("c", turn(0, 0), None); // « b » est la moins récente
        assert_eq!(c.len(), 2);
        assert!(c.snapshot("b").0.is_empty());
        let (msgs, sess) = c.snapshot("a");
        assert_eq!(msgs.len(), 4);
        assert_eq!(sess.as_deref(), Some("sess-a"));
        c.reset("a");
        assert!(c.snapshot("a").0.is_empty());
    }

    #[test]
    fn conversation_ids() {
        assert!(valid_conversation_id("onboarding"));
        assert!(valid_conversation_id("shell-1.2_x"));
        assert!(!valid_conversation_id(""));
        assert!(!valid_conversation_id("a/b"));
        assert!(!valid_conversation_id(&"x".repeat(65)));
    }
}
