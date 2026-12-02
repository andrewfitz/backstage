use super::Node;

const MAX_RESULTS: usize = 200;

#[derive(Default)]
pub(super) struct Fields {
    pub(super) name: String,
    pub(super) description: String,
    pub(super) identifier: String,
    pub(super) value: Option<String>,
    pub(super) password: bool,
}

impl Fields {
    pub(super) fn password() -> Self {
        Self {
            password: true,
            value: Some("••••••".into()),
            ..Self::default()
        }
    }
}

pub(super) struct Search {
    role: Option<String>,
    text: Option<String>,
    matches: Vec<Node>,
}

impl Search {
    pub(super) fn new(role: Option<&str>, text: Option<&str>) -> Self {
        Self {
            role: role.map(str::to_lowercase),
            text: text.map(str::to_lowercase),
            matches: Vec::new(),
        }
    }

    pub(super) fn matches_role(&self, role: &str) -> bool {
        self.role
            .as_deref()
            .is_none_or(|needle| role.to_lowercase().contains(needle))
    }

    pub(super) fn matches_text(&self, fields: &Fields) -> bool {
        self.text.as_deref().is_none_or(|needle| {
            needle.is_empty()
                || (!fields.password
                    && [
                        Some(fields.name.as_str()),
                        fields.value.as_deref(),
                        Some(fields.description.as_str()),
                        Some(fields.identifier.as_str()),
                    ]
                    .into_iter()
                    .flatten()
                    .any(|field| field.to_lowercase().contains(needle)))
        })
    }

    pub(super) fn push(&mut self, node: Node) {
        if !self.full() {
            self.matches.push(node);
        }
    }

    pub(super) fn full(&self) -> bool {
        self.matches.len() == MAX_RESULTS
    }

    pub(super) fn finish(self) -> Vec<Node> {
        self.matches
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Bounds;

    #[test]
    fn matches_case_insensitive_substrings_across_search_fields() {
        let fields = Fields {
            name: "Save changes".into(),
            description: "Writes the document".into(),
            identifier: "PrimaryAction".into(),
            value: Some("Ready to save".into()),
            password: false,
        };

        for text in ["CHANGES", "ready", "DoCuMeNt", "RYACT"] {
            let search = Search::new(Some("BUTTON"), Some(text));
            assert!(search.matches_role("SplitButton"));
            assert!(!search.matches_role("Edit"));
            assert!(search.matches_text(&fields));
        }

        assert!(!Search::new(None, Some("missing")).matches_text(&fields));
    }

    #[test]
    fn password_sentinel_and_contents_are_not_searchable() {
        let mut fields = Fields::password();
        assert_eq!(fields.value.as_deref(), Some("••••••"));
        assert!(!Search::new(None, Some("•••")).matches_text(&fields));
        fields.name = "secret".into();
        assert!(!Search::new(None, Some("secret")).matches_text(&fields));
        assert!(Search::new(Some("edit"), None).matches_text(&fields));
    }

    #[test]
    fn caps_results_at_two_hundred_in_discovery_order() {
        let mut search = Search::new(None, None);
        for index in 0..210 {
            assert_eq!(search.full(), index >= 200);
            search.push(Node {
                reference: index.to_string(),
                role: "Button".into(),
                name: String::new(),
                description: String::new(),
                identifier: String::new(),
                value: None,
                bounds: Bounds {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                },
                password: false,
                enabled: true,
                focused: false,
                actions: Vec::new(),
                children: Vec::new(),
            });
        }
        let matches = search.finish();
        assert_eq!(matches.len(), 200);
        assert_eq!(matches.last().unwrap().reference, "199");
    }
}
