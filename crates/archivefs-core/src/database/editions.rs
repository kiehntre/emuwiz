//! MAME set facts for One per Game. Read only.
use super::*;

type ArcadeEditionSets = (
    HashMap<String, crate::editions::ArcadeSet>,
    HashMap<String, crate::editions::arcade::SetFiles>,
);

impl Database {
    /// The stored MAME set records and the checksums recorded from their
    /// files, keyed by set name. A name with two different records settles
    /// nothing and is left out of both.
    pub(crate) fn arcade_edition_sets(&self) -> Result<ArcadeEditionSets> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT metadata_json FROM dat_expected_entries
                 WHERE ecosystem = 'mame' AND metadata_json IS NOT NULL",
            )
            .map_err(|error| db_error("failed to prepare MAME set facts", error))?;
        let mut rows = statement
            .query([])
            .map_err(|error| db_error("failed to query MAME set facts", error))?;
        let mut sets: HashMap<String, Option<crate::editions::ArcadeSet>> = HashMap::new();
        let mut observed = HashMap::new();
        while let Some(row) = rows
            .next()
            .map_err(|error| db_error("failed to read MAME set facts", error))?
        {
            let bytes: Vec<u8> = row
                .get(0)
                .map_err(|error| db_error("failed to read MAME set facts", error))?;
            // An unreadable record is one set without facts, not a failure.
            let Ok(stored) = serde_json::from_slice::<crate::editions::load::StoredSet>(&bytes)
            else {
                continue;
            };
            let held = stored.observed();
            let (name, set) = stored.into_set();
            observed.entry(name.clone()).or_insert(held);
            match sets.entry(name) {
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(Some(set));
                }
                std::collections::hash_map::Entry::Occupied(mut slot) => {
                    if slot.get().as_ref() != Some(&set) {
                        slot.insert(None);
                    }
                }
            }
        }
        // Two different records: what was recorded for it is not settled.
        observed.retain(|name, _| matches!(sets.get(name), Some(Some(_))));
        let sets = sets
            .into_iter()
            .filter_map(|(name, set)| set.map(|set| (name, set)))
            .collect();
        Ok((sets, observed))
    }
}
