//! The journal's side tables: the plot destinations (16513 to 16515) and the conversation log (16516 to 16520).
//!
//! Plot destinations: a list of (object tag, plot GUIDs). Measured on the 21 retail saves (pass 783): the tags are the
//! assists of a plot flag that is set and advances the plot (`advances_plot` 255), and the GUID is the plot entry's; the
//! list is not the set of all such assists (6 to 13 tags against 40 to 130 on the flags set), so which sets register an
//! entry is not derived. The tag repeats its GUID once per registration (`orz550ip_legion_final` holds 12 copies). GUESSED:
//! a flag newly set through the plot setter registers each of its advancing assists once; the loaded list is kept.
//!
//! Conversation log: the last 25 conversations (every one of the 21 saves holds exactly 25, and the saves in time order
//! slide by whole conversations), oldest first, each a list of lines (speaker name strref, 0 for the player; text strref;
//! 1 when the line is the player's reply). The port's own journal history (`record_conversation_line`) is this list.

use crate::script::funcs_misc::ConversationLine;
use aurora::gff4::FieldType;
use aurora::gff4_write::{Record, Value};

pub(crate) const DESTINATIONS: u32 = 16513;
const DEST_TAG: u32 = 16514;
const DEST_PLOTS: u32 = 16515;
pub(crate) const CONVERSATIONS: u32 = 16516;
const CONV_LINES: u32 = 16517;
const LINE_SPEAKER: u32 = 16518;
const LINE_TEXT: u32 = 16519;
const LINE_REPLY: u32 = 16520;

fn uint(r: &Record, label: u32) -> u32 {
    match r.get(label) {
        Some(Value::Uint32(v)) => *v,
        Some(Value::Uint16(v)) => u32::from(*v),
        Some(Value::Uint8(v)) => u32::from(*v),
        _ => 0,
    }
}

/// The saved destinations as (tag, plot GUID) pairs, in the saved order.
pub(crate) fn read_destinations(journal: &Record) -> Vec<(String, String)> {
    let Some(Value::List(_, rows)) = journal.get(DESTINATIONS) else {
        return Vec::new();
    };
    let mut pairs = Vec::new();
    for row in rows {
        let Value::Struct(row) = row else { continue };
        let Some(Value::String(tag)) = row.get(DEST_TAG) else {
            continue;
        };
        if let Some(Value::List(_, guids)) = row.get(DEST_PLOTS) {
            for guid in guids {
                if let Value::String(guid) = guid {
                    pairs.push((tag.clone(), guid.clone()));
                }
            }
        }
    }
    pairs
}

/// The destinations as the save holds them: one record per tag (in the order the tags first appear) with its GUIDs.
pub(crate) fn destinations_value(pairs: &[(String, String)]) -> Value {
    let mut tags: Vec<&str> = Vec::new();
    for (tag, _) in pairs {
        if !tags.contains(&tag.as_str()) {
            tags.push(tag);
        }
    }
    let rows = tags
        .into_iter()
        .map(|tag| {
            let mut row = Record::new();
            row.set(DEST_TAG, Value::String(tag.to_owned()));
            let guids = pairs
                .iter()
                .filter(|(t, _)| t == tag)
                .map(|(_, g)| Value::String(g.clone()))
                .collect();
            row.set(DEST_PLOTS, Value::List(FieldType::String, guids));
            Value::Struct(row)
        })
        .collect();
    Value::List(FieldType::Struct, rows)
}

/// The saved conversation log, oldest conversation first.
pub(crate) fn read_conversations(journal: &Record) -> Vec<Vec<ConversationLine>> {
    let Some(Value::List(_, rows)) = journal.get(CONVERSATIONS) else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|row| match row {
            Value::Struct(row) => Some(row),
            _ => None,
        })
        .map(|row| match row.get(CONV_LINES) {
            Some(Value::List(_, lines)) => lines
                .iter()
                .filter_map(|line| match line {
                    Value::Struct(l) => Some(ConversationLine {
                        speaker: uint(l, LINE_SPEAKER),
                        line: uint(l, LINE_TEXT),
                        player: uint(l, LINE_REPLY) != 0,
                    }),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        })
        .collect()
}

pub(crate) fn conversations_value(conversations: &[Vec<ConversationLine>]) -> Value {
    let rows = conversations
        .iter()
        .map(|lines| {
            let lines = lines
                .iter()
                .map(|l| {
                    let mut row = Record::new();
                    row.set(LINE_SPEAKER, Value::Uint32(l.speaker));
                    row.set(LINE_TEXT, Value::Uint32(l.line));
                    row.set(LINE_REPLY, Value::Uint8(u8::from(l.player)));
                    Value::Struct(row)
                })
                .collect();
            let mut row = Record::new();
            row.set(CONV_LINES, Value::List(FieldType::Struct, lines));
            Value::Struct(row)
        })
        .collect();
    Value::List(FieldType::Struct, rows)
}

#[cfg(test)]
mod round_trip {
    use super::*;

    #[test]
    fn the_side_tables_round_trip_through_a_journal_record() {
        let pairs: Vec<(String, String)> = [("a", "G1"), ("b", "G2"), ("a", "G1"), ("a", "G3")]
            .into_iter()
            .map(|(t, g)| (t.to_owned(), g.to_owned()))
            .collect();
        let convs = vec![
            vec![
                ConversationLine {
                    speaker: 63097,
                    line: 152732,
                    player: false,
                },
                ConversationLine {
                    speaker: 0,
                    line: 152844,
                    player: true,
                },
            ],
            Vec::new(),
        ];
        let mut journal = Record::new();
        journal.set(DESTINATIONS, destinations_value(&pairs));
        journal.set(CONVERSATIONS, conversations_value(&convs));
        // grouped by tag, the order of the first appearance kept: a, a, a, b
        let read = read_destinations(&journal);
        assert_eq!(read.len(), 4);
        assert_eq!(read[0], ("a".into(), "G1".into()));
        assert_eq!(read[3], ("b".into(), "G2".into()));
        assert_eq!(read_conversations(&journal), convs);
    }
}
