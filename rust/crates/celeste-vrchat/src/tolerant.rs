//! Reads VRChat's answers when one field isn't what it used to be.
//!
//! The API isn't documented and changes without notice. One new date format
//! used to cost the whole profile it was on, and with it the rank, age and
//! pronoun checks for everybody.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use serde_path_to_error::Segment;

/// `body` as a `T`. A field that can't be read counts as missing, and an
/// entry of a list that can't be read without it is left out. Fails only
/// when what is asked for itself can't be read.
pub fn read<T: DeserializeOwned>(body: &str) -> serde_json::Result<T> {
    serde_json::from_str(body).or_else(|error| match serde_json::from_str(body) {
        Ok(value) => repair(value, error),
        Err(_) => Err(error),
    })
}

pub fn read_value<T: DeserializeOwned>(value: Value) -> serde_json::Result<T> {
    T::deserialize(&value).or_else(|error| repair(value, error))
}

fn repair<T: DeserializeOwned>(mut value: Value, first: serde_json::Error) -> serde_json::Result<T> {
    // Far more than a page of a list has entries.
    for _ in 0..1000 {
        let error = match serde_path_to_error::deserialize(&value) {
            Ok(read) => return Ok(read),
            Err(error) => error,
        };
        let path: Vec<&Segment> = error.path().iter().collect();
        if !remove(&mut value, &path) {
            break;
        }
        warn_once(std::any::type_name::<T>(), error.path(), error.inner());
    }
    Err(first)
}

/// For a field that something is decided by: the roles behind a ban, the tags
/// behind a rank. `None` unless all of it can be read. Leaving out the part
/// that can't be would turn "can't tell" into "no", and a moderator into
/// somebody without a role.
pub fn whole<'de, D: Deserializer<'de>, T: DeserializeOwned>(from: D) -> Result<Option<T>, D::Error> {
    Ok(T::deserialize(Value::deserialize(from)?).ok())
}

/// Takes out what `path` leads to. `false` when that is everything.
fn remove(value: &mut Value, path: &[&Segment]) -> bool {
    let Some((last, parents)) = path.split_last() else { return false };
    let mut parent = value;
    for step in parents {
        let next = match step {
            Segment::Seq { index } => parent.get_mut(*index),
            Segment::Map { key } => parent.get_mut(key.as_str()),
            _ => None,
        };
        match next {
            Some(next) => parent = next,
            None => return false,
        }
    }
    match (last, parent) {
        (Segment::Map { key }, Value::Object(map)) => map.remove(key).is_some(),
        (Segment::Seq { index }, Value::Array(list)) if *index < list.len() => {
            list.remove(*index);
            true
        }
        _ => false,
    }
}

/// Once for each field, or a busy instance would fill the log with it.
fn warn_once(wanted: &'static str, path: &serde_path_to_error::Path, error: &serde_json::Error) {
    use std::collections::HashSet;
    static SAID: std::sync::Mutex<Option<HashSet<String>>> = std::sync::Mutex::new(None);
    let field: String = path.to_string().chars().filter(|c| !c.is_ascii_digit()).collect();
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.get_or_insert_default().insert(format!("{wanted} {field}")) {
        tracing::warn!("VRChat answered with something Celeste can't read, and goes on without it: {path} of {wanted}: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{GroupMember, User};

    #[test]
    fn one_odd_field_does_not_cost_the_profile() {
        let user: User = read(
            r#"{"id":"usr_1","displayName":"Someone","date_joined":"24/12/2026","tags":null,"pronouns":["she","her"]}"#,
        )
        .unwrap();
        assert_eq!(user.display_name.as_deref(), Some("Someone"));
        assert!(user.date_joined.is_none() && user.tags.is_none() && user.pronouns.is_none());
    }

    #[test]
    fn what_decides_something_is_read_whole_or_not_at_all() {
        let roles = |json: &str| read::<GroupMember>(&format!(r#"{{"userId":"usr_1"{json}}}"#)).unwrap().role_ids;
        assert_eq!(roles(r#","roleIds":["grol_1"]"#), Some(vec!["grol_1".to_string()]));
        assert_eq!(roles(r#","roleIds":[]"#), Some(Vec::new()));
        for unreadable in ["", r#","roleIds":null"#, r#","roleIds":["grol_1",{"id":"grol_2"}]"#, r#","roleIds":"grol_1""#] {
            assert_eq!(roles(unreadable), None, "{unreadable}");
        }
    }

    #[test]
    fn an_entry_that_cannot_be_read_is_left_out_of_its_list() {
        let users: Vec<User> = read(r#"[{"id":"usr_1"},{"id":7},"text",{"id":"usr_2","tags":"none"}]"#).unwrap();
        assert_eq!(users.iter().map(|user| user.id.as_str()).collect::<Vec<_>>(), ["usr_1", "usr_2"]);
    }

    #[test]
    fn what_was_asked_for_still_has_to_be_there() {
        assert!(read::<User>(r#"{"displayName":"No id"}"#).is_err());
        assert!(read::<User>(r#"{"id":5}"#).is_err());
        assert!(read::<User>("<html>").is_err());
        assert!(read::<Option<GroupMember>>("null").unwrap().is_none());
    }
}
