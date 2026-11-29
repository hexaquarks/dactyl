use reqwest::Url;

const MAX_RESULTS: &str = "25";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Query {
    category: Option<String>,
    terms: Vec<String>,
}

impl Query {
    pub fn new(category: Option<&str>, text: &str) -> Option<Self> {
        // Quotes and backslashes delimit plain-text terms so pasted API syntax cannot change the scope.
        let terms: Vec<_> = text
            .split(|character: char| character.is_whitespace() || matches!(character, '"' | '\\'))
            .filter(|term| !term.is_empty())
            .map(str::to_owned)
            .collect();

        if category.is_none() && terms.is_empty() {
            return None;
        }

        Some(Self {
            category: category.map(str::to_owned),
            terms,
        })
    }

    pub fn parameters(&self) -> [(&'static str, String); 4] {
        let terms: Vec<_> = self
            .terms
            .iter()
            .map(|term| format!("all:\"{term}\""))
            .collect();
        let text = terms.join(" AND ");
        let search_query = match (&self.category, terms.is_empty()) {
            (Some(category), true) => format!("cat:{category}"),
            (Some(category), false) => format!("cat:{category} AND ({text})"),
            (None, _) => text,
        };

        let sort_by = if terms.is_empty() {
            "submittedDate"
        } else {
            "relevance"
        };

        [
            ("search_query", search_query),
            ("sortBy", sort_by.to_owned()),
            ("sortOrder", "descending".to_owned()),
            ("max_results", MAX_RESULTS.to_owned()),
        ]
    }

    pub fn url(&self, endpoint: &Url) -> Url {
        let mut url = endpoint.clone();
        url.query_pairs_mut().extend_pairs(self.parameters());
        url
    }
}
