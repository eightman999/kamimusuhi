//! Reject duplicate keys when reading local GLB metadata.
use anyhow::Result;
use serde::{
    Deserialize, Deserializer,
    de::{self, MapAccess, SeqAccess, Visitor},
};
use serde_json::Value;
use std::fmt;
struct Unique(Value);
impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Unique;
            fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
                out.write_str("unambiguous JSON")
            }
            fn visit_bool<E>(self, x: bool) -> std::result::Result<Unique, E> {
                Ok(Unique(x.into()))
            }
            fn visit_unit<E>(self) -> std::result::Result<Unique, E> {
                Ok(Unique(Value::Null))
            }
            fn visit_i64<E>(self, x: i64) -> std::result::Result<Unique, E> {
                Ok(Unique(x.into()))
            }
            fn visit_u64<E>(self, x: u64) -> std::result::Result<Unique, E> {
                Ok(Unique(x.into()))
            }
            fn visit_f64<E>(self, x: f64) -> std::result::Result<Unique, E> {
                Ok(Unique(x.into()))
            }
            fn visit_str<E>(self, x: &str) -> std::result::Result<Unique, E> {
                Ok(Unique(x.into()))
            }
            fn visit_seq<S: SeqAccess<'de>>(
                self,
                mut items: S,
            ) -> std::result::Result<Unique, S::Error> {
                let mut list = vec![];
                while let Some(Unique(v)) = items.next_element()? {
                    list.push(v);
                }
                Ok(Unique(Value::Array(list)))
            }
            fn visit_map<M: MapAccess<'de>>(
                self,
                mut items: M,
            ) -> std::result::Result<Unique, M::Error> {
                let mut map = serde_json::Map::new();
                while let Some((k, Unique(v))) = items.next_entry::<String, Unique>()? {
                    if map.insert(k, v).is_some() {
                        return Err(de::Error::custom("duplicate key"));
                    }
                }
                Ok(Unique(Value::Object(map)))
            }
        }
        d.deserialize_any(V)
    }
}
pub fn loads(bytes: &[u8]) -> Result<Value> {
    Ok(serde_json::from_slice::<Unique>(bytes)?.0)
}
