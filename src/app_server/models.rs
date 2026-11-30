use serde_json::Value;

#[derive(Clone)]
pub struct Model {
    pub id: String,
    pub name: String,
    pub efforts: Vec<String>,
    pub default_effort: Option<String>,
    pub is_default: bool,
}

impl Model {
    pub(super) fn from_rpc(model: &Value) -> Option<Self> {
        let id = model["model"].as_str().or_else(|| model["id"].as_str())?;
        let name = model["displayName"].as_str().filter(|name| !name.is_empty()).unwrap_or(id);
        (model["hidden"] != true).then(|| Self {
            id: id.into(),
            name: name.into(),
            is_default: model["isDefault"] == true,
            default_effort: model["defaultReasoningEffort"].as_str().map(str::to_owned),
            efforts: model["supportedReasoningEfforts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|option| option["reasoningEffort"].as_str().map(str::to_owned))
                .collect(),
        })
    }
}
