use serde::de::{self, DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};

pub(super) struct DocOutput {
    pub(super) subagent: bool,
    pub(super) updated_at: Option<String>,
    pub(super) body: String,
    pub(super) saw_messages: bool,
}

pub(super) fn parse_doc(text: &str, max_nodes: usize, max_out_bytes: usize) -> Option<DocOutput> {
    let mut budget = Budget {
        nodes_left: max_nodes,
    };
    let mut de = serde_json::Deserializer::from_str(text);
    let doc = DocSeed {
        budget: &mut budget,
        max_out_bytes,
    }
    .deserialize(&mut de)
    .ok()?;
    (doc.saw_messages && de.end().is_ok()).then_some(doc)
}

pub(super) struct Budget {
    pub(super) nodes_left: usize,
}

impl Budget {
    fn take<E: de::Error>(&mut self) -> Result<(), E> {
        self.nodes_left = self
            .nodes_left
            .checked_sub(1)
            .ok_or_else(|| E::custom("JSON element limit exceeded"))?;
        Ok(())
    }
}

pub(super) struct BoundedValue<'a>(pub(super) &'a mut Budget);

impl<'de> DeserializeSeed<'de> for BoundedValue<'_> {
    type Value = Value;
    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for BoundedValue<'_> {
    type Value = Value;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("any JSON value")
    }
    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Value, E> {
        self.0.take()?;
        Ok(Value::Bool(v))
    }
    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Value, E> {
        self.0.take()?;
        Ok(Value::from(v))
    }
    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Value, E> {
        self.0.take()?;
        Ok(Value::from(v))
    }
    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Value, E> {
        self.0.take()?;
        Ok(serde_json::Number::from_f64(v).map_or(Value::Null, Value::Number))
    }
    fn visit_str<E: de::Error>(self, v: &str) -> Result<Value, E> {
        self.0.take()?;
        Ok(Value::String(v.to_owned()))
    }
    fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
        self.0.take()?;
        Ok(Value::Null)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        self.0.take()?;
        let mut out = Vec::new();
        while let Some(el) = seq.next_element_seed(BoundedValue(self.0))? {
            out.push(el);
        }
        Ok(Value::Array(out))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        self.0.take()?;
        let mut out = Map::new();
        while let Some(k) = map.next_key::<String>()? {
            let v = map.next_value_seed(BoundedValue(self.0))?;
            out.insert(k, v);
        }
        Ok(Value::Object(out))
    }
}

struct DocSeed<'a> {
    budget: &'a mut Budget,
    max_out_bytes: usize,
}

impl<'de> DeserializeSeed<'de> for DocSeed<'_> {
    type Value = DocOutput;
    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<DocOutput, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for DocSeed<'_> {
    type Value = DocOutput;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a Cline message list or session object")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<DocOutput, A::Error> {
        let mut body = String::new();
        stream_messages(seq, self.budget, self.max_out_bytes, &mut body)?;
        Ok(DocOutput {
            subagent: false,
            updated_at: None,
            body,
            saw_messages: true,
        })
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<DocOutput, A::Error> {
        self.budget.take()?;
        let mut out = DocOutput {
            subagent: false,
            updated_at: None,
            body: String::new(),
            saw_messages: false,
        };
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "agent" => {
                    let v = map.next_value_seed(BoundedValue(self.budget))?;
                    out.subagent = matches!(v.as_str(), Some("subagent" | "teammate"));
                }
                "updated_at" => {
                    let v = map.next_value_seed(BoundedValue(self.budget))?;
                    out.updated_at = super::parse_ts_value(&v);
                }
                "messages" => {
                    out.body.clear();
                    out.saw_messages = true;
                    map.next_value_seed(MessagesSeed {
                        budget: self.budget,
                        max_out_bytes: self.max_out_bytes,
                        body: &mut out.body,
                    })?;
                }
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(out)
    }
}

struct MessagesSeed<'a> {
    budget: &'a mut Budget,
    max_out_bytes: usize,
    body: &'a mut String,
}

impl<'de> DeserializeSeed<'de> for MessagesSeed<'_> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for MessagesSeed<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a messages array")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<(), A::Error> {
        stream_messages(seq, self.budget, self.max_out_bytes, self.body)
    }
}

fn stream_messages<'de, A: SeqAccess<'de>>(
    mut seq: A,
    budget: &mut Budget,
    max_out_bytes: usize,
    out: &mut String,
) -> Result<(), A::Error> {
    budget.take()?;
    let mut last_ts = None;
    let mut idx = 0usize;
    while let Some(msg) = seq.next_element_seed(BoundedValue(budget))? {
        super::rewrite_message(&msg, idx, &mut last_ts, out);
        idx += 1;
        if out.len() > max_out_bytes {
            return Err(de::Error::custom("output limit exceeded"));
        }
    }
    Ok(())
}
