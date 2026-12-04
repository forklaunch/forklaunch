use std::{
    collections::{HashMap, HashSet},
    fs::read_to_string,
    io::Write as IoWrite,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use convert_case::{Case, Casing};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_yml::{Value, from_str, from_value, to_string};
use termcolor::{StandardStream, WriteColor};
use uuid::Uuid;
use walkdir::WalkDir;

use super::manifest::{ManifestData, ProjectEntry};
use crate::{
    constants::{
        Database, ERROR_FAILED_TO_ADD_PROJECT_METADATA_TO_DOCKER_COMPOSE,
        ERROR_FAILED_TO_PARSE_DOCKER_COMPOSE, ERROR_FAILED_TO_READ_DOCKER_COMPOSE, Infrastructure,
        Module, Runtime, WorkerType,
    },
    core::manifest::{
        application::ApplicationManifestData, service::ServiceManifestData,
        worker::WorkerManifestData,
    },
};

const MINIO_IMAGE: &str = "cgr.dev/chainguard/minio@sha256:32c504bea4574d8f29d719b37bc0dad920ecf3e22b81dc5cea0bb105af2ce10f";

const MONGO_INIT_COMMAND: &str = r#"sh -c "sleep 5; mongosh --host mongodb:27017 --eval '
rs.initiate({
    _id: \"rs0\",
    members: [
        { _id: 0, host: \"mongodb:27017\" }
    ]
});
while (!rs.isMaster().ismaster) {
    print(\"Waiting for replica set initialization...\");
    sleep(1000);
}
print(\"Replica set initialized and primary elected\");
db.getSiblingDB(\"admin\").createUser({
    user: \"mongodb\",
    pwd: \"mongodb\",
    roles: [{ role: \"root\", db: \"admin\" }]
});
'""#;

#[derive(Debug, Serialize, Default, Clone)]
pub(crate) struct DockerCompose {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) version: Option<String>,
    pub(crate) volumes: IndexMap<String, DockerVolume>,
    pub(crate) networks: IndexMap<String, DockerNetwork>,
    pub(crate) services: IndexMap<String, DockerService>,

    #[serde(flatten)]
    pub(crate) additional_entries: HashMap<String, Value>,
}

impl<'de> Deserialize<'de> for DockerCompose {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::{MapAccess, Visitor};

        struct DockerComposeVisitor;

        impl<'de> Visitor<'de> for DockerComposeVisitor {
            type Value = DockerCompose;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a docker-compose object")
            }

            fn visit_map<M>(self, mut access: M) -> Result<Self::Value, M::Error>
            where
                M: MapAccess<'de>,
            {
                let mut compose = DockerCompose::default();

                while let Some((key, value)) = access.next_entry::<String, Value>()? {
                    match key.as_str() {
                        "version" => {
                            compose.version =
                                from_value(value).map_err(serde::de::Error::custom)?;
                        }
                        "volumes" => {
                            if let Value::Mapping(map) = value {
                                for (k, v) in map {
                                    let child_key = yaml_value_to_string(k);
                                    match from_value::<DockerVolume>(v.clone()) {
                                        Ok(vol) => {
                                            compose.volumes.insert(child_key, vol);
                                        }
                                        Err(_) => {
                                            compose
                                                .additional_entries
                                                .entry("volumes".to_string())
                                                .or_insert_with(|| {
                                                    Value::Mapping(Default::default())
                                                })
                                                .as_mapping_mut()
                                                .map(|m| m.insert(Value::String(child_key), v));
                                        }
                                    }
                                }
                            }
                            // ignore non-mapping volumes (shouldn't happen)
                        }
                        "networks" => {
                            if let Value::Mapping(map) = value {
                                for (k, v) in map {
                                    let child_key = yaml_value_to_string(k);
                                    match from_value::<DockerNetwork>(v.clone()) {
                                        Ok(net) => {
                                            compose.networks.insert(child_key, net);
                                        }
                                        Err(_) => {
                                            compose
                                                .additional_entries
                                                .entry("networks".to_string())
                                                .or_insert_with(|| {
                                                    Value::Mapping(Default::default())
                                                })
                                                .as_mapping_mut()
                                                .map(|m| m.insert(Value::String(child_key), v));
                                        }
                                    }
                                }
                            }
                        }
                        "services" => {
                            compose.services =
                                from_value(value).map_err(serde::de::Error::custom)?;
                        }
                        _ => {
                            compose.additional_entries.insert(key, value);
                        }
                    }
                }

                Ok(compose)
            }
        }

        deserializer.deserialize_map(DockerComposeVisitor)
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(untagged)]
pub(crate) enum HealthTest {
    String(String),
    List(Vec<String>),
}

impl Default for HealthTest {
    fn default() -> Self {
        HealthTest::String(String::new())
    }
}

#[derive(Debug, Serialize, Default, Clone)]
pub(crate) struct Healthcheck {
    pub(crate) test: HealthTest,
    pub(crate) interval: String,
    pub(crate) timeout: String,
    pub(crate) retries: i32,
    pub(crate) start_period: String,

    #[serde(flatten)]
    pub(crate) additional_properties: IndexMap<String, Value>,
}

impl<'de> Deserialize<'de> for Healthcheck {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::{MapAccess, Visitor};

        struct HealthcheckVisitor;

        impl<'de> Visitor<'de> for HealthcheckVisitor {
            type Value = Healthcheck;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a healthcheck object")
            }

            fn visit_map<M>(self, mut access: M) -> Result<Self::Value, M::Error>
            where
                M: MapAccess<'de>,
            {
                let mut healthcheck = Healthcheck::default();
                let mut additional_properties = IndexMap::new();

                while let Some((key, value)) = access.next_entry::<String, Value>()? {
                    match key.as_str() {
                        "test" => {
                            healthcheck.test =
                                from_value(value).map_err(serde::de::Error::custom)?
                        }
                        "interval" => {
                            healthcheck.interval =
                                from_value(value).map_err(serde::de::Error::custom)?
                        }
                        "timeout" => {
                            healthcheck.timeout =
                                from_value(value).map_err(serde::de::Error::custom)?
                        }
                        "retries" => {
                            healthcheck.retries =
                                from_value(value).map_err(serde::de::Error::custom)?
                        }
                        "start_period" => {
                            healthcheck.start_period =
                                from_value(value).map_err(serde::de::Error::custom)?
                        }
                        _ => {
                            additional_properties.insert(key, value);
                        }
                    }
                }

                healthcheck.additional_properties = additional_properties;
                Ok(healthcheck)
            }
        }

        deserializer.deserialize_map(HealthcheckVisitor)
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(untagged)]
pub(crate) enum Command {
    Simple(String),
    Multiple(Vec<String>),
}

impl Command {
    pub(crate) fn iter(&self) -> Box<dyn Iterator<Item = &String> + '_> {
        match self {
            Command::Simple(s) => Box::new(std::iter::once(s)),
            Command::Multiple(v) => Box::new(v.iter()),
        }
    }

    pub(crate) fn iter_mut(&mut self) -> Box<dyn Iterator<Item = &mut String> + '_> {
        match self {
            Command::Simple(s) => Box::new(std::iter::once(s)),
            Command::Multiple(v) => Box::new(v.iter_mut()),
        }
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub(crate) enum Restart {
    #[serde(rename = "always")]
    Always,
    #[serde(rename = "unless-stopped")]
    UnlessStopped,
    #[serde(rename = "on-failure")]
    OnFailure,
    #[serde(rename = "no")]
    No,
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub(crate) enum DependencyCondition {
    #[default]
    #[serde(rename = "service_started")]
    ServiceStarted,
    #[serde(rename = "service_healthy")]
    ServiceHealthy,
    #[serde(rename = "service_completed_successfully")]
    ServiceCompletedSuccessfully,
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub(crate) struct DependsOn {
    #[serde(default)]
    pub(crate) condition: DependencyCondition,
    #[serde(flatten)]
    pub(crate) additional_properties: IndexMap<String, Value>,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct DockerService {
    pub(crate) hostname: Option<String>,
    pub(crate) container_name: Option<String>,
    pub(crate) image: Option<String>,
    pub(crate) restart: Option<Restart>,
    pub(crate) build: Option<DockerBuild>,
    pub(crate) environment: Option<IndexMap<String, String>>,
    pub(crate) depends_on: Option<IndexMap<String, DependsOn>>,
    pub(crate) ports: Option<Vec<String>>,
    pub(crate) networks: Option<Vec<String>>,
    pub(crate) volumes: Option<Vec<String>>,
    pub(crate) working_dir: Option<String>,
    pub(crate) entrypoint: Option<Command>,
    pub(crate) command: Option<Command>,
    pub(crate) healthcheck: Option<Healthcheck>,

    pub(crate) additional_properties: IndexMap<String, Value>,
    pub(crate) structured_fields: HashMap<String, Value>,
}

impl Serialize for DockerService {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        let mut emitted = HashSet::new();
        macro_rules! field {
            ($name:ident) => {
                if let Some(value) = &self.$name {
                    map.serialize_entry(stringify!($name), value)?;
                    emitted.insert(stringify!($name));
                }
            };
        }
        field!(hostname);
        field!(container_name);
        field!(image);
        field!(restart);
        field!(build);
        field!(environment);
        field!(depends_on);
        for (name, values) in [
            ("ports", &self.ports),
            ("networks", &self.networks),
            ("volumes", &self.volumes),
        ] {
            if let Some(values) = values {
                let value = self
                    .structured_value(name, values)
                    .map_err(serde::ser::Error::custom)?;
                map.serialize_entry(name, &value)?;
                emitted.insert(name);
            }
        }
        field!(working_dir);
        field!(entrypoint);
        field!(command);
        field!(healthcheck);
        for (key, value) in &self.additional_properties {
            if !emitted.contains(key.as_str()) {
                map.serialize_entry(key, value)?;
            }
        }
        map.end()
    }
}

impl DockerService {
    pub(crate) fn renamed_structured_fields(&self, old: &str, new: &str) -> HashMap<String, Value> {
        let mut fields = self.structured_fields.clone();
        if let Some(Value::Mapping(networks)) = fields.get_mut("networks") {
            *networks = networks
                .clone()
                .into_iter()
                .map(|(key, value)| {
                    let key = if let Value::String(key) = key {
                        Value::String(key.replace(old, new))
                    } else {
                        key
                    };
                    (key, value)
                })
                .collect();
        }
        if let Some(Value::Sequence(volumes)) = fields.get_mut("volumes") {
            for volume in volumes {
                if let Value::Mapping(options) = volume {
                    for key in ["source", "target"] {
                        if let Some(Value::String(value)) =
                            options.get_mut(Value::String(key.into()))
                        {
                            *value = value.replace(old, new);
                        }
                    }
                }
            }
        }
        fields
    }

    fn structured_value(
        &self,
        name: &str,
        values: &[String],
    ) -> std::result::Result<Value, String> {
        match self.structured_fields.get(name) {
            Some(Value::Mapping(original)) if name == "networks" => {
                let mut mapping = serde_yml::Mapping::new();
                for name in values {
                    let key = Value::String(name.clone());
                    mapping.insert(
                        key.clone(),
                        original.get(&key).cloned().unwrap_or(Value::Null),
                    );
                }
                Ok(Value::Mapping(mapping))
            }
            Some(Value::Sequence(original)) => {
                let canonical = original
                    .iter()
                    .map(|value| canonical_service_item(name, value))
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                let mut used = vec![false; original.len()];
                let mut output = Vec::new();
                for value in values {
                    if let Some(index) = canonical
                        .iter()
                        .enumerate()
                        .position(|(index, key)| !used[index] && key == value)
                    {
                        used[index] = true;
                        output.push(original[index].clone());
                    } else {
                        output.push(Value::String(value.clone()));
                    }
                }
                Ok(Value::Sequence(output))
            }
            _ => Ok(Value::Sequence(
                values.iter().cloned().map(Value::String).collect(),
            )),
        }
    }

    fn parse_structured_field(
        &mut self,
        name: &str,
        value: Value,
    ) -> std::result::Result<Option<Vec<String>>, String> {
        if value.is_null() {
            return Ok(None);
        }
        if name == "networks" {
            if let Value::Mapping(mapping) = &value {
                let names = mapping
                    .keys()
                    .map(|key| {
                        key.as_str()
                            .map(str::to_owned)
                            .ok_or_else(|| "Network names must be strings".into())
                    })
                    .collect::<std::result::Result<Vec<_>, String>>()?;
                self.structured_fields.insert(name.into(), value);
                return Ok(Some(names));
            }
        }
        let Value::Sequence(sequence) = &value else {
            return Err(format!("{name} must be a sequence or supported mapping"));
        };
        let names = sequence
            .iter()
            .map(|value| canonical_service_item(name, value))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if sequence.iter().any(Value::is_mapping) {
            self.structured_fields.insert(name.into(), value);
        }
        Ok(Some(names))
    }
}

/// Host bindings may include IPv4/IPv6 addresses, protocols and port ranges.
pub(crate) fn compose_host_port(port: &str) -> Option<i32> {
    let mut parts = port.split('/').next()?.rsplit(':');
    let target = parts.next()?;
    let published = parts.next().unwrap_or(target);
    published.rsplit('-').next()?.parse().ok()
}

fn canonical_service_item(name: &str, value: &Value) -> std::result::Result<String, String> {
    fn scalar(value: &Value) -> Option<String> {
        match value {
            Value::String(value) => Some(value.clone()),
            Value::Number(value) => Some(value.to_string()),
            _ => None,
        }
    }
    if let Some(value) = scalar(value) {
        return Ok(value);
    }
    let Value::Mapping(mapping) = value else {
        return Err(format!("Invalid {name} entry"));
    };
    let get = |key: &str| mapping.get(Value::String(key.into())).and_then(scalar);
    match name {
        "ports" => {
            let target =
                get("target").ok_or_else(|| "A long port entry requires target".to_string())?;
            let published = get("published");
            let host = get("host_ip");
            Ok(format!(
                "{}{}{target}/{}",
                host.map(|host| format!("{host}:")).unwrap_or_default(),
                published.map(|port| format!("{port}:")).unwrap_or_default(),
                get("protocol").unwrap_or_else(|| "tcp".into())
            ))
        }
        "volumes" => {
            let target =
                get("target").ok_or_else(|| "A long volume entry requires target".to_string())?;
            let read_only = mapping
                .get(Value::String("read_only".into()))
                .and_then(Value::as_bool)
                == Some(true);
            Ok(format!(
                "{}{target}{}",
                get("source")
                    .map(|source| format!("{source}:"))
                    .unwrap_or_default(),
                if read_only { ":ro" } else { "" }
            ))
        }
        _ => Err(format!("Invalid {name} entry")),
    }
}

fn parse_service_dependencies(
    value: Value,
) -> std::result::Result<Option<IndexMap<String, DependsOn>>, String> {
    match value {
        Value::Null => Ok(None),
        Value::Sequence(names) => names
            .into_iter()
            .map(|name| {
                name.as_str()
                    .map(|name| (name.to_owned(), DependsOn::default()))
                    .ok_or_else(|| "Dependency names must be strings".into())
            })
            .collect::<std::result::Result<IndexMap<_, _>, _>>()
            .map(Some),
        Value::Mapping(entries) => entries
            .into_iter()
            .map(|(name, value)| {
                let name = name
                    .as_str()
                    .ok_or_else(|| "Dependency names must be strings".to_string())?
                    .to_owned();
                let dependency = if value.is_null() {
                    DependsOn::default()
                } else {
                    from_value(value).map_err(|error| error.to_string())?
                };
                Ok((name, dependency))
            })
            .collect::<std::result::Result<IndexMap<_, _>, String>>()
            .map(Some),
        _ => Err("Dependencies must be a list or mapping".into()),
    }
}

#[allow(dead_code)]
fn deserialize_environment<'de, D>(
    deserializer: D,
) -> Result<Option<IndexMap<String, String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw: Option<IndexMap<String, Value>> = Option::deserialize(deserializer)?;
    let mapped = raw.map(|env| {
        env.into_iter()
            .map(|(key, value)| (key, yaml_value_to_string(value)))
            .collect::<IndexMap<_, _>>()
    });
    Ok(mapped)
}

#[allow(dead_code)]
fn yaml_value_to_string(value: Value) -> String {
    match value {
        Value::String(s) => s,
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => String::new(),
        Value::Sequence(seq) => seq
            .into_iter()
            .map(yaml_value_to_string)
            .collect::<Vec<_>>()
            .join(","),
        Value::Mapping(map) => {
            let mut pairs = Vec::new();
            for (k, v) in map {
                pairs.push(format!(
                    "{}={}",
                    yaml_value_to_string(k),
                    yaml_value_to_string(v)
                ));
            }
            pairs.join(",")
        }
        Value::Tagged(tagged) => yaml_value_to_string(tagged.value),
    }
}

fn parse_environment_value(value: Value) -> Result<Option<IndexMap<String, String>>> {
    match value {
        Value::Null => Ok(None),
        Value::Mapping(map) => {
            let mut env = IndexMap::new();
            for (k, v) in map {
                env.insert(yaml_value_to_string(k), yaml_value_to_string(v));
            }
            Ok(Some(env))
        }
        Value::Sequence(seq) => {
            let mut env = IndexMap::new();
            for item in seq {
                let entry = yaml_value_to_string(item);
                if let Some((key, val)) = entry.split_once('=') {
                    env.insert(key.to_string(), val.to_string());
                } else {
                    env.insert(entry, String::new());
                }
            }
            Ok(Some(env))
        }
        Value::String(s) => {
            if let Some((key, val)) = s.split_once('=') {
                let mut env = IndexMap::new();
                env.insert(key.to_string(), val.to_string());
                Ok(Some(env))
            } else {
                Ok(None)
            }
        }
        other => {
            let type_name = match &other {
                Value::Number(_) => "Number",
                Value::Bool(_) => "Bool",
                Value::Tagged(_) => "Tagged",
                _ => "Unknown",
            };
            Err(anyhow::anyhow!(
                "Unsupported environment value type in parse_environment_value: {} (value: {})",
                type_name,
                yaml_value_to_string(other)
            ))
        }
    }
}

impl<'de> Deserialize<'de> for DockerService {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::{MapAccess, Visitor};

        struct DockerServiceVisitor;

        impl<'de> Visitor<'de> for DockerServiceVisitor {
            type Value = DockerService;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a docker service object")
            }

            fn visit_map<M>(self, mut access: M) -> Result<Self::Value, M::Error>
            where
                M: MapAccess<'de>,
            {
                let mut service = DockerService::default();
                let mut additional_properties = IndexMap::new();

                while let Some((key, value)) = access.next_entry::<String, Value>()? {
                    match key.as_str() {
                        // Fields we strictly need — fail on parse error
                        "hostname" => {
                            service.hostname =
                                from_value(value).map_err(serde::de::Error::custom)?
                        }
                        "container_name" => {
                            service.container_name =
                                from_value(value).map_err(serde::de::Error::custom)?
                        }
                        "image" => {
                            service.image = from_value(value).map_err(serde::de::Error::custom)?
                        }
                        "environment" => {
                            service.environment =
                                parse_environment_value(value).map_err(serde::de::Error::custom)?;
                        }
                        "ports" => {
                            service.ports = service
                                .parse_structured_field("ports", value)
                                .map_err(serde::de::Error::custom)?
                        }
                        "networks" => {
                            service.networks = service
                                .parse_structured_field("networks", value)
                                .map_err(serde::de::Error::custom)?
                        }
                        "volumes" => {
                            service.volumes = service
                                .parse_structured_field("volumes", value)
                                .map_err(serde::de::Error::custom)?
                        }
                        // Lenient fields — store raw value on parse failure
                        "restart" => match from_value(value.clone()) {
                            Ok(v) => service.restart = v,
                            Err(_) => {
                                additional_properties.insert(key, value);
                            }
                        },
                        "build" => match from_value(value.clone()) {
                            Ok(v) => service.build = v,
                            Err(_) => {
                                additional_properties.insert(key, value);
                            }
                        },
                        "depends_on" => match parse_service_dependencies(value.clone()) {
                            Ok(v) => service.depends_on = v,
                            Err(_) => {
                                additional_properties.insert(key, value);
                            }
                        },
                        "working_dir" => match from_value(value.clone()) {
                            Ok(v) => service.working_dir = v,
                            Err(_) => {
                                additional_properties.insert(key, value);
                            }
                        },
                        "entrypoint" => match from_value(value.clone()) {
                            Ok(v) => service.entrypoint = v,
                            Err(_) => {
                                additional_properties.insert(key, value);
                            }
                        },
                        "command" => match from_value(value.clone()) {
                            Ok(v) => service.command = v,
                            Err(_) => {
                                additional_properties.insert(key, value);
                            }
                        },
                        "healthcheck" => match from_value(value.clone()) {
                            Ok(v) => service.healthcheck = v,
                            Err(_) => {
                                additional_properties.insert(key, value);
                            }
                        },
                        _ => {
                            additional_properties.insert(key, value);
                        }
                    }
                }

                service.additional_properties = additional_properties;
                Ok(service)
            }
        }

        deserializer.deserialize_map(DockerServiceVisitor)
    }
}

#[derive(Debug, Serialize, Default, Clone)]
pub(crate) struct DockerVolume {
    pub(crate) driver: String,

    #[serde(flatten)]
    pub(crate) additional_properties: IndexMap<String, Value>,
}

impl<'de> Deserialize<'de> for DockerVolume {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        // Accept null/empty as default, otherwise parse as map
        let value = Value::deserialize(deserializer)?;
        match value {
            Value::Null => Ok(DockerVolume::default()),
            Value::Mapping(map) => {
                let mut vol = DockerVolume::default();
                for (k, v) in map {
                    let key = yaml_value_to_string(k);
                    match key.as_str() {
                        "driver" => {
                            vol.driver = from_value(v).unwrap_or_default();
                        }
                        _ => {
                            vol.additional_properties.insert(key, v);
                        }
                    }
                }
                Ok(vol)
            }
            // String short-form (e.g., volume defined as just a string)
            Value::String(s) => Ok(DockerVolume {
                driver: s,
                additional_properties: IndexMap::new(),
            }),
            _ => Ok(DockerVolume::default()),
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub(crate) struct DockerBuild {
    pub(crate) context: String,
    pub(crate) dockerfile: String,
    #[serde(flatten)]
    pub(crate) additional_properties: IndexMap<String, Value>,
}

#[derive(Debug, Serialize, Default, Clone)]
pub(crate) struct DockerNetwork {
    pub(crate) name: String,
    pub(crate) driver: String,

    #[serde(flatten)]
    pub(crate) additional_properties: IndexMap<String, Value>,
}

impl<'de> Deserialize<'de> for DockerNetwork {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        match value {
            Value::Null => Ok(DockerNetwork::default()),
            Value::Mapping(map) => {
                let mut net = DockerNetwork::default();
                for (k, v) in map {
                    let key = yaml_value_to_string(k);
                    match key.as_str() {
                        "name" => {
                            net.name = from_value(v).unwrap_or_default();
                        }
                        "driver" => {
                            net.driver = from_value(v).unwrap_or_default();
                        }
                        _ => {
                            net.additional_properties.insert(key, v);
                        }
                    }
                }
                Ok(net)
            }
            Value::String(s) => Ok(DockerNetwork {
                name: s,
                driver: String::new(),
                additional_properties: IndexMap::new(),
            }),
            _ => Ok(DockerNetwork::default()),
        }
    }
}

pub(crate) const MINIO_INIT: &str = "minio-init";

/// Buckets the generated `minio-init` job creates.
pub(crate) fn minio_buckets(docker_compose: &DockerCompose) -> Vec<String> {
    let Some(Command::Simple(entrypoint)) = docker_compose
        .services
        .get(MINIO_INIT)
        .and_then(|service| service.entrypoint.as_ref())
    else {
        return vec![];
    };
    entrypoint
        .split_whitespace()
        .filter_map(|word| word.trim_matches('"').strip_prefix("local/"))
        .map(str::to_owned)
        .collect()
}

/// The one-shot MinIO job creates every bucket the stack needs (telemetry and
/// each service's `S3_BUCKET`), so object stores never have to create their own.
pub(crate) fn ensure_minio_buckets(
    docker_compose: &mut DockerCompose,
    app_name: &str,
    buckets: &[&str],
) {
    let mut all = minio_buckets(docker_compose);
    for bucket in buckets {
        if !bucket.is_empty() && !all.iter().any(|existing| existing == bucket) {
            all.push((*bucket).to_owned());
        }
    }
    all.sort();
    let create: Vec<String> = all
        .iter()
        .map(|bucket| format!("mc mb --ignore-existing local/{bucket}"))
        .collect();
    let mut service = docker_compose
        .services
        .get(MINIO_INIT)
        .cloned()
        .unwrap_or_else(|| DockerService {
            image: Some(MINIO_IMAGE.to_string()),
            networks: Some(vec![format!("{}-network", app_name)]),
            depends_on: Some(IndexMap::from([(
                "minio".to_string(),
                DependsOn {
                    condition: DependencyCondition::ServiceHealthy,
                    ..Default::default()
                },
            )])),
            ..Default::default()
        });
    service.entrypoint = Some(Command::Simple(format!(
        "/bin/sh -c \"mc alias set local http://minio:9000 minioadmin minioadmin && {}\"",
        create.join(" && ")
    )));
    docker_compose
        .services
        .insert(MINIO_INIT.to_string(), service);
}

/// Local PostgreSQL shared by every project. Per-project roles and databases are
/// provisioned by the generated `postgresql-provision` job.
pub(crate) fn postgresql_service(app_name: &str) -> DockerService {
    DockerService {
        image: Some(DEFAULT_POSTGRES_IMAGE.to_string()),
        container_name: Some(format!("{}-postgresql", app_name)),
        hostname: Some("postgresql".to_string()),
        restart: Some(Restart::UnlessStopped),
        ports: Some(vec!["127.0.0.1:5432:5432".to_string()]),
        environment: Some(IndexMap::from([
            ("POSTGRES_USER".to_string(), "postgresql".to_string()),
            ("POSTGRES_PASSWORD".to_string(), "postgresql".to_string()),
            ("POSTGRES_HOST_AUTH_METHOD".to_string(), "trust".to_string()),
        ])),
        networks: Some(vec![format!("{}-network", app_name)]),
        volumes: Some(vec![format!(
            "{}-postgresql-data:/var/lib/postgresql",
            app_name
        )]),
        healthcheck: Some(Healthcheck {
            test: HealthTest::List(vec![
                "CMD-SHELL".to_string(),
                "pg_isready -U postgresql -h localhost".to_string(),
            ]),
            interval: "10s".to_string(),
            timeout: "5s".to_string(),
            retries: 5,
            start_period: "30s".to_string(),
            additional_properties: IndexMap::new(),
        }),
        ..Default::default()
    }
}

/// Add the shared PostgreSQL service and its data volume when absent.
pub(crate) fn ensure_postgresql_service(docker_compose: &mut DockerCompose, app_name: &str) {
    if docker_compose.services.contains_key("postgresql") {
        return;
    }
    docker_compose
        .services
        .insert("postgresql".to_string(), postgresql_service(app_name));
    docker_compose
        .volumes
        .entry(format!("{}-postgresql-data", app_name))
        .or_insert_with(|| DockerVolume {
            driver: "local".to_string(),
            ..Default::default()
        });
}

/// Containers reach the broker at `kafka:29092`; host processes at `127.0.0.1:9092`.
pub(crate) const KAFKA_INTERNAL_BROKERS: &str = "kafka:29092";
pub(crate) const KAFKA_HOST_BROKERS: &str = "127.0.0.1:9092";

/// Single-node KRaft Kafka (no ZooKeeper), shared by every Kafka project.
pub(crate) fn kafka_service(app_name: &str) -> DockerService {
    // Deterministic cluster ID based on app name using UUID v5
    let cluster_id = Uuid::new_v5(
        &Uuid::NAMESPACE_DNS,
        format!("{}-kafka-cluster", app_name).as_bytes(),
    )
    .to_string();
    DockerService {
        image: Some("confluentinc/cp-kafka:latest".to_string()),
        hostname: Some("kafka".to_string()),
        container_name: Some(format!("{}-kafka", app_name)),
        ports: Some(vec![
            "127.0.0.1:9092:9092".to_string(),
            "127.0.0.1:29092:29092".to_string(),
        ]),
        environment: Some(IndexMap::from([
            ("KAFKA_BROKER_ID".to_string(), "1".to_string()),
            ("KAFKA_NODE_ID".to_string(), "1".to_string()),
            (
                "KAFKA_LISTENER_SECURITY_PROTOCOL_MAP".to_string(),
                "PLAINTEXT:PLAINTEXT,PLAINTEXT_HOST:PLAINTEXT,CONTROLLER:PLAINTEXT".to_string(),
            ),
            (
                "KAFKA_LISTENERS".to_string(),
                "PLAINTEXT://0.0.0.0:29092,CONTROLLER://0.0.0.0:9093,PLAINTEXT_HOST://0.0.0.0:9092"
                    .to_string(),
            ),
            (
                // IPv4 literal: macOS resolves `localhost` to ::1 first.
                "KAFKA_ADVERTISED_LISTENERS".to_string(),
                "PLAINTEXT://kafka:29092,PLAINTEXT_HOST://127.0.0.1:9092".to_string(),
            ),
            (
                "KAFKA_INTER_BROKER_LISTENER_NAME".to_string(),
                "PLAINTEXT".to_string(),
            ),
            (
                "KAFKA_CONTROLLER_LISTENER_NAMES".to_string(),
                "CONTROLLER".to_string(),
            ),
            (
                "KAFKA_PROCESS_ROLES".to_string(),
                "broker,controller".to_string(),
            ),
            (
                "KAFKA_CONTROLLER_QUORUM_VOTERS".to_string(),
                "1@localhost:9093".to_string(),
            ),
            ("KAFKA_CLUSTER_ID".to_string(), cluster_id),
            (
                "KAFKA_LOG_DIRS".to_string(),
                "/tmp/kraft-combined-logs".to_string(),
            ),
            (
                "KAFKA_OFFSETS_TOPIC_REPLICATION_FACTOR".to_string(),
                "1".to_string(),
            ),
            (
                "KAFKA_TRANSACTION_STATE_LOG_MIN_ISR".to_string(),
                "1".to_string(),
            ),
            (
                "KAFKA_TRANSACTION_STATE_LOG_REPLICATION_FACTOR".to_string(),
                "1".to_string(),
            ),
            ("KAFKA_NUM_PARTITIONS".to_string(), "1".to_string()),
            (
                "KAFKA_GROUP_INITIAL_REBALANCE_DELAY_MS".to_string(),
                "0".to_string(),
            ),
            (
                "KAFKA_AUTO_CREATE_TOPICS_ENABLE".to_string(),
                "true".to_string(),
            ),
        ])),
        networks: Some(vec![format!("{}-network", app_name)]),
        healthcheck: Some(Healthcheck {
            test: HealthTest::List(vec![
                "CMD-SHELL".to_string(),
                "kafka-topics --bootstrap-server kafka:29092 --list >/dev/null 2>&1 || exit 1"
                    .to_string(),
            ]),
            interval: "15s".to_string(),
            timeout: "12s".to_string(),
            retries: 5,
            start_period: "30s".to_string(),
            additional_properties: IndexMap::new(),
        }),
        ..Default::default()
    }
}

pub(crate) fn add_otel_to_docker_compose<'a>(
    app_name: &str,
    docker_compose: &'a mut DockerCompose,
    manifest_data: &ApplicationManifestData,
) -> Result<&'a mut DockerCompose> {
    let context_path = get_relative_context_path(
        &manifest_data.docker_compose_path,
        &manifest_data.modules_path,
    );

    // Ensure the network definition exists
    let network_name = format!("{}-network", app_name);
    if !docker_compose.networks.contains_key(&network_name) {
        docker_compose.networks.insert(
            network_name.clone(),
            DockerNetwork {
                name: network_name.clone(),
                driver: "bridge".to_string(),
                ..Default::default()
            },
        );
    }

    // NOTE ON IMAGE PINS: every image below is pinned to the same version the
    // ForkLaunch deployment agent runs in production. Floating `:latest` is what
    // allowed this stack to drift away from production -- production moved to
    // Mimir while local kept running Prometheus, so no local test could
    // reproduce production behaviour and a health-check mismatch reached prod.
    // Bump these deliberately, in step with the production template.

    // MinIO (S3-compatible object store for Tempo, Loki and Mimir)
    if !docker_compose.services.contains_key("minio") {
        let mut minio_environment = IndexMap::new();
        minio_environment.insert("MINIO_ROOT_USER".to_string(), "minioadmin".to_string());
        minio_environment.insert("MINIO_ROOT_PASSWORD".to_string(), "minioadmin".to_string());

        docker_compose.services.insert(
            "minio".to_string(),
            DockerService {
                // MinIO no longer publishes community images; Chainguard's build ships
                // both `minio` and `mc` (used by the healthcheck and bucket init).
                image: Some(MINIO_IMAGE.to_string()),
                container_name: Some(format!("{}-minio", app_name)),
                restart: Some(Restart::Always),
                environment: Some(minio_environment),
                ports: Some(vec![
                    "127.0.0.1:9000:9000".to_string(),
                    "127.0.0.1:9001:9001".to_string(),
                ]),
                networks: Some(vec![format!("{}-network", app_name)]),
                volumes: Some(vec!["minio-data:/data".to_string()]),
                command: Some(Command::Simple(
                    "server /data --console-address :9001".to_string(),
                )),
                healthcheck: Some(Healthcheck {
                    test: HealthTest::List(vec![
                        "CMD".to_string(),
                        "mc".to_string(),
                        "ready".to_string(),
                        "local".to_string(),
                    ]),
                    interval: "30s".to_string(),
                    timeout: "10s".to_string(),
                    retries: 3,
                    start_period: "30s".to_string(),
                    additional_properties: IndexMap::new(),
                }),
                ..Default::default()
            },
        );
    }

    if !docker_compose.volumes.contains_key("minio-data") {
        docker_compose.volumes.insert(
            "minio-data".to_string(),
            DockerVolume {
                driver: "local".to_string(),
                ..Default::default()
            },
        );
    }

    // MinIO init (create telemetry bucket, keeping any service buckets)
    ensure_minio_buckets(docker_compose, app_name, &["forklaunch-telemetry"]);

    // Tempo (distributed tracing backend)
    docker_compose.services.insert(
        "tempo".to_string(),
        DockerService {
            image: Some("grafana/tempo:3.0.0".to_string()),
            command: Some(Command::Simple(
                "-target=all -config.file=/etc/tempo.yaml".to_string(),
            )),
            // Host port 4317 is deliberately not published: the OTel collector
            // is the only front door for OTLP and reaches Tempo over the
            // compose network.
            ports: Some(vec!["127.0.0.1:3200:3200".to_string()]),
            volumes: Some(vec![
                format!(
                    "{}/monitoring/tempo.yaml:/etc/tempo.yaml",
                    context_path.to_string_lossy()
                ),
                "tempo-data:/var/tempo".to_string(),
            ]),
            networks: Some(vec![format!("{}-network", app_name)]),
            depends_on: Some(IndexMap::from([(
                "minio-init".to_string(),
                DependsOn {
                    condition: DependencyCondition::ServiceCompletedSuccessfully,
                    ..Default::default()
                },
            )])),
            // The Tempo image is distroless (just `/tempo`): no shell, wget or
            // curl. The binary's own `-health` flag probes /ready and exits 0/1.
            healthcheck: Some(Healthcheck {
                test: HealthTest::List(vec![
                    "CMD".to_string(),
                    "/tempo".to_string(),
                    "-health".to_string(),
                    "-health.url=http://localhost:3200/ready".to_string(),
                ]),
                interval: "10s".to_string(),
                timeout: "10s".to_string(),
                retries: 12,
                start_period: "30s".to_string(),
                additional_properties: IndexMap::new(),
            }),
            ..Default::default()
        },
    );

    // Loki (log aggregation)
    docker_compose.services.insert(
        "loki".to_string(),
        DockerService {
            image: Some("grafana/loki:3.7.7".to_string()),
            command: Some(Command::Simple(
                "-config.file=/etc/loki/local-config.yaml".to_string(),
            )),
            ports: Some(vec!["127.0.0.1:3100:3100".to_string()]),
            volumes: Some(vec![
                format!(
                    "{}/monitoring/loki.yaml:/etc/loki/local-config.yaml",
                    context_path.to_string_lossy()
                ),
                "loki-data:/loki".to_string(),
            ]),
            networks: Some(vec![format!("{}-network", app_name)]),
            depends_on: Some(IndexMap::from([(
                "minio-init".to_string(),
                DependsOn {
                    condition: DependencyCondition::ServiceCompletedSuccessfully,
                    ..Default::default()
                },
            )])),
            // No healthcheck: the Loki image ships only `/usr/bin/loki`, which
            // has no health-probe mode, and no shell, wget or curl. A check
            // here could never pass. Dependents use `service_started`.
            ..Default::default()
        },
    );

    // Mimir (metrics). Replaces Prometheus + the Thanos sidecar, matching what
    // the deployment agent runs in production.
    //
    // The health path MUST be /ready. Mimir answers Prometheus's /-/healthy with
    // a 404 -- that exact mismatch, left behind after the production migration,
    // failed every ALB health check and crash-looped the production monitoring
    // task. Keeping the local stack on the same engine and the same path is the
    // point of this definition.
    for volume in ["mimir-data", "loki-data", "tempo-data"] {
        if !docker_compose.volumes.contains_key(volume) {
            docker_compose.volumes.insert(
                volume.to_string(),
                DockerVolume {
                    driver: "local".to_string(),
                    ..Default::default()
                },
            );
        }
    }

    docker_compose.services.insert(
        "mimir".to_string(),
        DockerService {
            image: Some("grafana/mimir:3.2.0".to_string()),
            ports: Some(vec!["127.0.0.1:9090:9090".to_string()]),
            volumes: Some(vec![
                format!(
                    "{}/monitoring/mimir.yaml:/etc/mimir/mimir.yaml",
                    context_path.to_string_lossy()
                ),
                "mimir-data:/data".to_string(),
            ]),
            command: Some(Command::Simple(
                "-config.file=/etc/mimir/mimir.yaml".to_string(),
            )),
            networks: Some(vec![format!("{}-network", app_name)]),
            depends_on: Some(IndexMap::from([
                (
                    "minio-init".to_string(),
                    DependsOn {
                        condition: DependencyCondition::ServiceCompletedSuccessfully,
                        ..Default::default()
                    },
                ),
                (
                    "memcached".to_string(),
                    DependsOn {
                        condition: DependencyCondition::ServiceStarted,
                        ..Default::default()
                    },
                ),
            ])),
            // No healthcheck: the Mimir image ships only `/bin/mimir`, which has
            // no health-probe mode, and no shell, wget or curl. A check here
            // could never pass. Dependents use `service_started`. Production
            // still probes /ready from the load balancer (see note above).
            ..Default::default()
        },
    );

    // memcached: query cache for Mimir's bucket store. Present in production.
    docker_compose.services.insert(
        "memcached".to_string(),
        DockerService {
            image: Some("memcached:1.6-alpine".to_string()),
            command: Some(Command::Simple("-m 64".to_string())),
            networks: Some(vec![format!("{}-network", app_name)]),
            ..Default::default()
        },
    );

    // Grafana (dashboards). LOCAL ONLY -- production runs no Grafana; the
    // ForkLaunch dashboard queries the backends directly.
    docker_compose.services.insert(
        "grafana".to_string(),
        DockerService {
            image: Some("grafana/grafana:12.3.1".to_string()),
            ports: Some(vec!["127.0.0.1:3000:3000".to_string()]),
            volumes: Some(vec![
                format!("{}/monitoring/grafana-provisioning/datasources:/etc/grafana/provisioning/datasources", context_path.to_string_lossy()),
                format!("{}/monitoring/grafana-provisioning/dashboards:/etc/grafana/provisioning/dashboards", context_path.to_string_lossy())
            ]),
            networks: Some(vec![format!("{}-network", app_name)]),
            // The Grafana image is Alpine-based; busybox wget is present.
            healthcheck: Some(Healthcheck {
                test: HealthTest::List(vec![
                    "CMD".to_string(),
                    "wget".to_string(),
                    "--no-verbose".to_string(),
                    "--tries=1".to_string(),
                    "--spider".to_string(),
                    "http://localhost:3000/api/health".to_string(),
                ]),
                interval: "30s".to_string(),
                timeout: "10s".to_string(),
                retries: 3,
                start_period: "30s".to_string(),
                additional_properties: IndexMap::new(),
            }),
            ..Default::default()
        },
    );

    // OTel Collector.
    //
    // Must be the `-contrib` distribution: metrics reach Mimir through the
    // `prometheus_remote_write` exporter, which the core image does not ship.
    // Port 8889 is gone with Prometheus -- it was the scrape endpoint Prometheus
    // pulled from. Mimir does not scrape; the collector pushes to it.
    docker_compose.services.insert(
        "otel-collector".to_string(),
        DockerService {
            image: Some("otel/opentelemetry-collector-contrib:0.159.0".to_string()),
            command: Some(Command::Simple(
                "--config=/etc/otel-collector-config.yaml".to_string(),
            )),
            ports: Some(vec![
                "127.0.0.1:4317:4317".to_string(),
                "127.0.0.1:4318:4318".to_string(),
                "127.0.0.1:13133:13133".to_string(),
            ]),
            volumes: Some(vec![format!(
                "{}/monitoring/otel-collector-config.yaml:/etc/otel-collector-config.yaml",
                context_path.to_string_lossy()
            )]),
            networks: Some(vec![format!("{}-network", app_name)]),
            depends_on: Some(IndexMap::from([
                (
                    "mimir".to_string(),
                    DependsOn {
                        condition: DependencyCondition::ServiceStarted,
                        ..Default::default()
                    },
                ),
                (
                    "loki".to_string(),
                    DependsOn {
                        condition: DependencyCondition::ServiceStarted,
                        ..Default::default()
                    },
                ),
                (
                    "tempo".to_string(),
                    DependsOn {
                        condition: DependencyCondition::ServiceStarted,
                        ..Default::default()
                    },
                ),
            ])),
            // No healthcheck: the collector image is distroless (just
            // `/otelcol-contrib`). The `health_check` extension serves
            // :13133 (published for host-side probes), but nothing inside the
            // image can call it. Dependents use `service_started`.
            ..Default::default()
        },
    );

    Ok(docker_compose)
}

pub(crate) fn add_redis_to_docker_compose<'a>(
    app_name: &str,
    docker_compose: &'a mut DockerCompose,
    environment: &mut IndexMap<String, String>,
    redis_partition: u32,
) -> Result<&'a mut DockerCompose> {
    // Ensure the network definition exists
    let network_name = format!("{}-network", app_name);
    if !docker_compose.networks.contains_key(&network_name) {
        docker_compose.networks.insert(
            network_name.clone(),
            DockerNetwork {
                name: network_name.clone(),
                driver: "bridge".to_string(),
                ..Default::default()
            },
        );
    }

    environment.insert(
        "REDIS_URL".to_string(),
        format!("redis://redis:6379/{}", redis_partition),
    );
    if !docker_compose.services.contains_key("redis") {
        docker_compose.services.insert(
            "redis".to_string(),
            DockerService {
                image: Some("redis/redis-stack-server:latest".to_string()),
                container_name: Some(format!("{}-redis", app_name)),
                restart: Some(Restart::Always),
                ports: Some(vec!["127.0.0.1:6379:6379".to_string()]),
                networks: Some(vec![format!("{}-network", app_name)]),
                healthcheck: Some(Healthcheck {
                    test: HealthTest::List(vec![
                        "CMD".to_string(),
                        "redis-cli".to_string(),
                        "ping".to_string(),
                    ]),
                    interval: "10s".to_string(),
                    timeout: "5s".to_string(),
                    retries: 5,
                    start_period: "10s".to_string(),
                    additional_properties: IndexMap::new(),
                }),
                ..Default::default()
            },
        );
    }
    Ok(docker_compose)
}

pub(crate) fn remove_redis_from_docker_compose<'a>(
    docker_compose: &'a mut DockerCompose,
    environment: &mut IndexMap<String, String>,
) -> Result<&'a mut DockerCompose> {
    environment.shift_remove("REDIS_URL");
    if docker_compose.services.contains_key("redis") {
        docker_compose.services.shift_remove("redis");
    }
    Ok(docker_compose)
}

pub(crate) fn add_s3_to_docker_compose<'a>(
    app_name: &str,
    service_name: &str,
    docker_compose: &'a mut DockerCompose,
    environment: &mut IndexMap<String, String>,
) -> Result<&'a mut DockerCompose> {
    // Ensure the network definition exists
    let network_name = format!("{}-network", app_name);
    if !docker_compose.networks.contains_key(&network_name) {
        docker_compose.networks.insert(
            network_name.clone(),
            DockerNetwork {
                name: network_name.clone(),
                driver: "bridge".to_string(),
                ..Default::default()
            },
        );
    }

    environment.insert("S3_URL".to_string(), "http://minio:9000".to_string());
    environment.insert(
        "S3_BUCKET".to_string(),
        format!("{}-{}-dev", app_name, service_name).to_string(),
    );
    environment.insert("S3_REGION".to_string(), "us-east-1".to_string());
    environment.insert("S3_ACCESS_KEY_ID".to_string(), "minioadmin".to_string());
    environment.insert("S3_SECRET_ACCESS_KEY".to_string(), "minioadmin".to_string());
    if !docker_compose.services.contains_key("minio") {
        let mut minio_environment = IndexMap::new();
        minio_environment.insert("MINIO_ROOT_USER".to_string(), "minioadmin".to_string());
        minio_environment.insert("MINIO_ROOT_PASSWORD".to_string(), "minioadmin".to_string());

        docker_compose.services.insert(
            "minio".to_string(),
            DockerService {
                image: Some(MINIO_IMAGE.to_string()),
                container_name: Some(format!("{}-minio", app_name)),
                restart: Some(Restart::Always),
                environment: Some(minio_environment),
                ports: Some(vec![
                    "127.0.0.1:9000:9000".to_string(),
                    "127.0.0.1:9001:9001".to_string(),
                ]),
                networks: Some(vec![format!("{}-network", app_name)]),
                volumes: Some(vec!["minio-data:/data".to_string()]),
                command: Some(Command::Simple(
                    "server /data --console-address :9001".to_string(),
                )),
                healthcheck: Some(Healthcheck {
                    test: HealthTest::List(vec![
                        "CMD".to_string(),
                        "mc".to_string(),
                        "ready".to_string(),
                        "local".to_string(),
                    ]),
                    interval: "30s".to_string(),
                    timeout: "10s".to_string(),
                    retries: 3,
                    start_period: "30s".to_string(),
                    additional_properties: IndexMap::new(),
                }),
                ..Default::default()
            },
        );
    }

    if !docker_compose.volumes.contains_key("minio-data") {
        docker_compose.volumes.insert(
            "minio-data".to_string(),
            DockerVolume {
                driver: "local".to_string(),
                ..Default::default()
            },
        );
    }

    Ok(docker_compose)
}

pub(crate) fn remove_s3_from_docker_compose<'a>(
    docker_compose: &'a mut DockerCompose,
    environment: &mut IndexMap<String, String>,
) -> Result<&'a mut DockerCompose> {
    environment.shift_remove("S3_URL");
    environment.shift_remove("S3_REGION");
    environment.shift_remove("S3_ACCESS_KEY_ID");
    environment.shift_remove("S3_SECRET_ACCESS_KEY");
    environment.shift_remove("S3_BUCKET");
    // MinIO itself stays: the telemetry stack uses it too.
    // `clean_up_unused_infrastructure_services` drops it once nothing does.
    Ok(docker_compose)
}

pub(crate) fn remove_service_from_docker_compose<'a>(
    docker_compose: &'a mut DockerCompose,
    service_name: &str,
) -> Result<&'a mut DockerCompose> {
    if docker_compose.services.contains_key(service_name) {
        docker_compose.services.shift_remove(service_name);
    }
    Ok(docker_compose)
}

pub(crate) fn remove_worker_from_docker_compose<'a>(
    docker_compose: &'a mut DockerCompose,
    worker_name: &str,
) -> Result<&'a mut DockerCompose> {
    if docker_compose
        .services
        .contains_key(format!("{}-{}", worker_name, "server").as_str())
    {
        docker_compose
            .services
            .shift_remove(format!("{}-{}", worker_name, "server").as_str());
    }
    if docker_compose
        .services
        .contains_key(format!("{}-{}", worker_name, "worker").as_str())
    {
        docker_compose
            .services
            .shift_remove(format!("{}-{}", worker_name, "worker").as_str());
    }
    Ok(docker_compose)
}

pub(crate) fn add_kafka_to_docker_compose<'a>(
    app_name: &str,
    project_name: &str,
    docker_compose: &'a mut DockerCompose,
    environment: &mut IndexMap<String, String>,
) -> Result<&'a mut DockerCompose> {
    // Ensure the network definition exists
    let network_name = format!("{}-network", app_name);
    if !docker_compose.networks.contains_key(&network_name) {
        docker_compose.networks.insert(
            network_name.clone(),
            DockerNetwork {
                name: network_name.clone(),
                driver: "bridge".to_string(),
                ..Default::default()
            },
        );
    }

    environment.insert("KAFKA_BROKERS".to_string(), "kafka:29092".to_string());
    environment.insert(
        "KAFKA_CLIENT_ID".to_string(),
        format!("{}-kafka-{}-client", app_name, project_name),
    );
    environment.insert(
        "KAFKA_GROUP_ID".to_string(),
        format!("{}-kafka-group", app_name),
    );

    docker_compose
        .services
        .insert("kafka".to_string(), kafka_service(app_name));

    environment.insert(
        "QUEUE_NAME".to_string(),
        format!("{}-{}-dev", app_name, project_name),
    );

    docker_compose.services.insert(
        "kafka-init".to_string(),
        DockerService {
            image: Some("confluentinc/cp-kafka:latest".to_string()),
            depends_on: Some(IndexMap::from([(
                "kafka".to_string(),
                DependsOn {
                    condition: DependencyCondition::ServiceHealthy,
                    ..Default::default()
                },
            )])),
            networks: Some(vec![format!("{}-network", app_name)]),
            entrypoint: Some(Command::Multiple(vec!["/bin/bash".to_string(), "-lc".to_string()])),
            command: Some(Command::Simple(format!(
                r#"set -e
until kafka-topics --bootstrap-server kafka:29092 --list; do
  echo 'Waiting for Kafka to be ready...'
  sleep 2
done
kafka-topics --bootstrap-server kafka:29092 --create --if-not-exists --topic {}-{}-dev --partitions 1 --replication-factor 1 || true
echo 'Ensure topic {}-{}-dev is fully initialized (leader assigned)'
for i in {{1..30}}; do
  DESC=$(kafka-topics --bootstrap-server kafka:29092 --describe --topic {}-{}-dev || true)
  echo "$DESC"
  if echo "$DESC" | grep -q "Leader:"; then
    if ! echo "$DESC" | grep -q "Leader: -1"; then
      echo 'Topic leader assigned.'
      break
    fi
  fi
  echo 'Waiting for topic leader assignment...'
  sleep 2
done
echo 'Topic {}-{}-dev ready'"#,
                app_name, project_name, app_name, project_name, app_name, project_name, app_name, project_name
            ))),
            ..Default::default()
        },
    );

    Ok(docker_compose)
}

/// The PostgreSQL image every application uses unless a module needs more.
pub(crate) const DEFAULT_POSTGRES_IMAGE: &str = "postgres:latest";
/// PostgreSQL with the pgvector extension, needed by the mlse module's vector
/// search. The major version (18) and Debian base (trixie) match what
/// `postgres:latest` resolves to, so an existing application's data volume
/// and collations stay compatible when it is switched over. Bump both
/// together.
pub(crate) const PGVECTOR_POSTGRES_IMAGE: &str = "pgvector/pgvector:pg18-trixie";

/// Chooses the image for the application's single shared PostgreSQL service.
///
/// The service is rewritten every time a service or worker is added, so the
/// choice has to be sticky: once any service needs pgvector, later additions
/// must keep it, or adding an unrelated module would silently drop the
/// extension out from under mlse. The pgvector image is the official
/// PostgreSQL image plus the extension, so every other service keeps working
/// on it unchanged.
pub(crate) fn postgres_image(needs_pgvector: bool, existing: Option<&DockerService>) -> String {
    let existing_has_pgvector = existing
        .and_then(|service| service.image.as_deref())
        .is_some_and(|image| image.starts_with("pgvector/"));
    if needs_pgvector || existing_has_pgvector {
        PGVECTOR_POSTGRES_IMAGE.to_string()
    } else {
        DEFAULT_POSTGRES_IMAGE.to_string()
    }
}

pub(crate) fn add_database_to_docker_compose(
    manifest_data: &ManifestData,
    docker_compose: &mut DockerCompose,
    environment: &mut IndexMap<String, String>,
) -> Result<()> {
    if let ManifestData::Worker(worker_data) = manifest_data {
        if !worker_data.is_database_enabled {
            return Ok(());
        }
    }
    // A service created with `--database none` gets no local database.
    if let ManifestData::Service(service_data) = manifest_data
        && !service_data.is_database_enabled
    {
        return Ok(());
    }

    let app_name = match manifest_data {
        ManifestData::Service(service_data) => &service_data.app_name,
        ManifestData::Worker(worker_data) => &worker_data.app_name,
        _ => unreachable!(),
    };

    // Ensure the network definition exists
    let network_name = format!("{}-network", app_name);
    if !docker_compose.networks.contains_key(&network_name) {
        docker_compose.networks.insert(
            network_name.clone(),
            DockerNetwork {
                name: network_name.clone(),
                driver: "bridge".to_string(),
                ..Default::default()
            },
        );
    }

    let database = match manifest_data {
        ManifestData::Service(service_data) => &service_data.database,
        ManifestData::Worker(worker_data) => &worker_data.database.as_ref().unwrap(),
        _ => unreachable!(),
    };

    let name = match manifest_data {
        ManifestData::Service(service_data) => &service_data.service_name,
        ManifestData::Worker(worker_data) => &worker_data.worker_name,
        _ => unreachable!(),
    };

    let mut active_databases = HashSet::new();
    for (_, service) in docker_compose.services.iter_mut() {
        if let Some(container_name) = &service.container_name {
            if Database::VARIANTS.contains(&container_name.as_str()) {
                active_databases.insert(container_name.as_str());
            }
        }
    }

    if !active_databases.contains(&database.as_str()) {
        match database.parse()? {
            Database::PostgreSQL => {
                let mut service = postgresql_service(app_name);
                service.image = Some(postgres_image(
                    matches!(manifest_data, ManifestData::Service(service_data) if service_data.is_mlse),
                    docker_compose.services.get("postgresql"),
                ));
                docker_compose
                    .services
                    .insert("postgresql".to_string(), service);
                environment.insert("DB_NAME".to_string(), format!("{}-{}-dev", app_name, name));
                environment.insert("DB_HOST".to_string(), "postgresql".to_string());
                environment.insert("DB_USER".to_string(), "postgresql".to_string());
                environment.insert("DB_PASSWORD".to_string(), "postgresql".to_string());
                environment.insert("DB_PORT".to_string(), "5432".to_string());
                docker_compose.volumes.insert(
                    format!("{}-postgresql-data", app_name),
                    DockerVolume {
                        driver: "local".to_string(),
                        ..Default::default()
                    },
                );
            }
            Database::MongoDB => {
                docker_compose.services.insert(
                    "mongodb".to_string(),
                    DockerService {
                        image: Some("mongo:latest".to_string()),
                        hostname: Some("mongodb".to_string()),
                        container_name: Some(format!("{}-mongodb", app_name)),
                        restart: Some(Restart::UnlessStopped),
                        command: Some(Command::Multiple(vec![
                            "--replSet".to_string(),
                            "rs0".to_string(),
                            "--logpath".to_string(),
                            "/var/log/mongodb/mongod.log".to_string(),
                        ])),
                        environment: Some(IndexMap::from([(
                            "MONGO_INITDB_DATABASE".to_string(),
                            format!("{}-dev", app_name),
                        )])),
                        ports: Some(vec!["127.0.0.1:27017:27017".to_string()]),
                        networks: Some(vec![format!("{}-network", app_name)]),
                        volumes: Some(vec![format!("{}-mongodb-data:/data/db", app_name)]),
                        healthcheck: Some(Healthcheck {
                            test: HealthTest::List(vec![
                                "CMD-SHELL".to_string(),
                                "mongosh --eval 'db.runCommand(\"ping\").ok' localhost:27017/test --quiet".to_string(),
                            ]),
                            interval: "2s".to_string(),
                            timeout: "3s".to_string(),
                            retries: 5,
                            start_period: "3s".to_string(),
                            additional_properties: IndexMap::new(),
                        }),
                        ..Default::default()
                    },
                );
                docker_compose.services.insert(
                    "mongo-init".to_string(),
                    DockerService {
                        image: Some("mongo:latest".to_string()),
                        depends_on: Some(IndexMap::from([(
                            "mongodb".to_string(),
                            DependsOn {
                                condition: DependencyCondition::ServiceStarted,
                                ..Default::default()
                            },
                        )])),
                        networks: Some(vec![format!("{}-network", app_name)]),
                        command: Some(Command::Simple(MONGO_INIT_COMMAND.to_string())),
                        ..Default::default()
                    },
                );
                environment.insert("DB_NAME".to_string(), format!("{}-{}-dev", app_name, name));
                environment.insert("DB_HOST".to_string(), "mongodb".to_string());
                environment.insert("DB_USER".to_string(), "mongodb".to_string());
                environment.insert("DB_PASSWORD".to_string(), "mongodb".to_string());
                environment.insert("DB_PORT".to_string(), "27017".to_string());
                docker_compose.volumes.insert(
                    format!("{}-mongodb-data", app_name),
                    DockerVolume {
                        driver: "local".to_string(),
                        ..Default::default()
                    },
                );
            }
            Database::MySQL => {
                docker_compose.services.insert(
                    "mysql".to_string(),
                    DockerService {
                        image: Some("mysql:latest".to_string()),
                        container_name: Some(format!("{}-mysql", app_name)),
                        hostname: Some("mysql".to_string()),
                        restart: Some(Restart::UnlessStopped),
                        ports: Some(vec!["3306:3306".to_string()]),
                        environment: Some(IndexMap::from([
                            ("MYSQL_ROOT_PASSWORD".to_string(), "mysql".to_string()),
                            ("MYSQL_USER".to_string(), "mysql".to_string()),
                            ("MYSQL_PASSWORD".to_string(), "mysql".to_string()),
                            ("MYSQL_DATABASE".to_string(), format!("{}-dev", app_name)),
                        ])),
                        networks: Some(vec![format!("{}-network", app_name)]),
                        volumes: Some(vec![format!("{}-mysql-data:/var/lib/mysql", app_name)]),
                        healthcheck: Some(Healthcheck {
                            test: HealthTest::List(vec![
                                "CMD-SHELL".to_string(),
                                "mysqladmin ping -h localhost -u $${MYSQL_USER} -p$${MYSQL_PASSWORD}"
                                    .to_string(),
                            ]),
                            interval: "10s".to_string(),
                            timeout: "5s".to_string(),
                            retries: 5,
                            start_period: "30s".to_string(),
                            additional_properties: IndexMap::new(),
                        }),
                        ..Default::default()
                    },
                );
                environment.insert("DB_NAME".to_string(), format!("{}-{}-dev", app_name, name));
                environment.insert("DB_HOST".to_string(), "mysql".to_string());
                environment.insert("DB_USER".to_string(), "mysql".to_string());
                environment.insert("DB_PASSWORD".to_string(), "mysql".to_string());
                environment.insert("DB_PORT".to_string(), "3306".to_string());
                docker_compose.volumes.insert(
                    format!("{}-mysql-data", app_name),
                    DockerVolume {
                        driver: "local".to_string(),
                        ..Default::default()
                    },
                );
            }
            Database::MariaDB => {
                docker_compose.services.insert(
                    "mariadb".to_string(),
                    DockerService {
                        image: Some("mariadb:latest".to_string()),
                        container_name: Some(format!("{}-mariadb", app_name)),
                        hostname: Some("mariadb".to_string()),
                        restart: Some(Restart::UnlessStopped),
                        ports: Some(vec!["3306:3306".to_string()]),
                        environment: Some(IndexMap::from([
                            ("MARIADB_ROOT_PASSWORD".to_string(), "mariadb".to_string()),
                            ("MARIADB_USER".to_string(), "mariadb".to_string()),
                            ("MARIADB_PASSWORD".to_string(), "mariadb".to_string()),
                            ("MARIADB_DATABASE".to_string(), format!("{}-dev", app_name)),
                        ])),
                        networks: Some(vec![format!("{}-network", app_name)]),
                        volumes: Some(vec![format!("{}-mariadb-data:/var/lib/mysql", app_name)]),
                        healthcheck: Some(Healthcheck {
                            test: HealthTest::List(vec![
                                "CMD-SHELL".to_string(),
                                "mysqladmin ping -h localhost -u $${MARIADB_USER} -p$${MARIADB_PASSWORD}".to_string(),
                            ]),
                            interval: "10s".to_string(),
                            timeout: "5s".to_string(),
                            retries: 5,
                            start_period: "30s".to_string(),
                            additional_properties: IndexMap::new(),
                        }),
                        ..Default::default()
                    },
                );
                environment.insert("DB_NAME".to_string(), format!("{}-{}-dev", app_name, name));
                environment.insert("DB_HOST".to_string(), "mariadb".to_string());
                environment.insert("DB_USER".to_string(), "mariadb".to_string());
                environment.insert("DB_PASSWORD".to_string(), "mariadb".to_string());
                environment.insert("DB_PORT".to_string(), "3306".to_string());
                docker_compose.volumes.insert(
                    format!("{}-mariadb-data", app_name),
                    DockerVolume {
                        driver: "local".to_string(),
                        ..Default::default()
                    },
                );
            }
            Database::MsSQL => {
                docker_compose.services.insert(
                    "mssql".to_string(),
                    DockerService {
                        image: Some("mcr.microsoft.com/mssql/server:latest".to_string()),
                        container_name: Some(format!("{}-mssql", app_name)),
                        hostname: Some("mssql".to_string()),
                        restart: Some(Restart::UnlessStopped),
                        ports: Some(vec!["1433:1433".to_string()]),
                        environment: Some(IndexMap::from([
                            ("ACCEPT_EULA".to_string(), "Y".to_string()),
                            ("SA_PASSWORD".to_string(), "Mssql123!".to_string()),
                            ("MSSQL_PID".to_string(), "Developer".to_string()),
                        ])),
                        networks: Some(vec![format!("{}-network", app_name)]),
                        volumes: Some(vec![format!("{}-mssql-data:/var/opt/mssql", app_name)]),
                        healthcheck: Some(Healthcheck {
                            test: HealthTest::List(vec![
                                "CMD-SHELL".to_string(),
                                "/opt/mssql-tools/bin/sqlcmd -S localhost -U sa -P \"$${SA_PASSWORD}\" -Q 'SELECT 1' || exit 1".to_string(),
                            ]),
                            interval: "10s".to_string(),
                            timeout: "5s".to_string(),
                            retries: 5,
                            start_period: "30s".to_string(),
                            additional_properties: IndexMap::new(),
                        }),
                        ..Default::default()
                    },
                );
                environment.insert("DB_NAME".to_string(), format!("{}-{}-dev", app_name, name));
                environment.insert("DB_HOST".to_string(), "mssql".to_string());
                environment.insert("DB_USER".to_string(), "sa".to_string());
                environment.insert("DB_PASSWORD".to_string(), "Mssql123!".to_string());
                environment.insert("DB_PORT".to_string(), "1433".to_string());
                docker_compose.volumes.insert(
                    format!("{}-mssql-data", app_name),
                    DockerVolume {
                        driver: "local".to_string(),
                        ..Default::default()
                    },
                );
            }
            Database::SQLite => {
                environment.insert("DB_NAME".to_string(), format!("{}-{}-dev", app_name, name));
                environment.shift_remove("DB_HOST");
                environment.shift_remove("DB_USER");
                environment.shift_remove("DB_PASSWORD");
                environment.shift_remove("DB_PORT");
            }
            Database::BetterSQLite => {
                environment.insert("DB_NAME".to_string(), format!("{}-{}-dev", app_name, name));
                environment.shift_remove("DB_HOST");
                environment.shift_remove("DB_USER");
                environment.shift_remove("DB_PASSWORD");
                environment.shift_remove("DB_PORT");
            }
            Database::LibSQL => {
                environment.insert("DB_NAME".to_string(), format!("{}-{}-dev", app_name, name));
                environment.shift_remove("DB_HOST");
                environment.shift_remove("DB_USER");
                environment.shift_remove("DB_PASSWORD");
                environment.shift_remove("DB_PORT");
            }
        }
    }

    Ok(())
}

pub(crate) fn clean_up_unused_infrastructure_services(
    docker_compose: &mut DockerCompose,
    projects: Vec<ProjectEntry>,
) -> Result<()> {
    let mut infrastructure_in_use = HashSet::new();

    for project in projects {
        if let Some(resources) = project.resources {
            if let Some(database) = resources.database {
                infrastructure_in_use.insert(database);
            }
            if let Some(cache) = resources.cache {
                infrastructure_in_use.insert(cache);
            }
            if let Some(queue) = resources.queue {
                let queue = queue.clone();
                infrastructure_in_use.insert(queue);
            }
            if let Some(object_store) = resources.object_store {
                infrastructure_in_use.insert(object_store);
            }
        }
    }

    let mut all_infrastructure_set = HashSet::from(Database::VARIANTS);
    all_infrastructure_set.extend(Infrastructure::VARIANTS);
    all_infrastructure_set.extend(
        WorkerType::VARIANTS
            .iter()
            .filter(|r#type| r#type.parse::<WorkerType>().ok() != Some(WorkerType::Database)),
    );

    let all_infrastructure_set = all_infrastructure_set
        .iter()
        .map(|infrastructure| infrastructure.to_string())
        .collect::<HashSet<String>>();

    let unused_infrastructure = all_infrastructure_set
        .difference(&infrastructure_in_use)
        .flat_map(|component| match component.parse::<Infrastructure>() {
            Ok(Infrastructure::Redis) => vec!["redis".to_string()],
            Ok(Infrastructure::S3) => vec!["minio".to_string()],
            _ => match component.parse::<Database>() {
                Ok(Database::MongoDB) => vec!["mongodb".to_string(), "mongo-init".to_string()],
                _ => vec![component.to_string()],
            },
        });

    let unused_infrastructure: std::vec::Vec<String> = unused_infrastructure.collect();
    for infrastructure in unused_infrastructure.iter().cloned() {
        // No project declares it, but something else in the stack may still
        // run on it: MinIO backs the telemetry bucket (`minio-init`), and a
        // module can reach Redis without declaring a cache. Removing it would
        // break that service, so only drop what nothing else references.
        // Services removed along with it (MongoDB's `mongo-init`) do not count.
        if service_still_referenced_outside(docker_compose, &infrastructure, &unused_infrastructure)
        {
            continue;
        }
        let removed = docker_compose
            .services
            .shift_remove(&infrastructure.to_string())
            .is_some();
        // A database's named data volume goes with it, unless another
        // service still mounts it.
        if removed && infrastructure.parse::<Database>().is_ok() {
            let suffix = format!("-{infrastructure}-data");
            let mounted = |volume: &str| {
                docker_compose.services.values().any(|service| {
                    service.volumes.as_ref().is_some_and(|volumes| {
                        volumes
                            .iter()
                            .any(|mount| mount.split(':').next() == Some(volume))
                    })
                })
            };
            let orphaned: Vec<String> = docker_compose
                .volumes
                .keys()
                .filter(|volume| volume.ends_with(&suffix) && !mounted(volume))
                .cloned()
                .collect();
            for volume in orphaned {
                docker_compose.volumes.shift_remove(&volume);
            }
        }
    }

    Ok(())
}

/// [`service_still_referenced`], not counting references from `ignored`.
fn service_still_referenced_outside(
    docker_compose: &DockerCompose,
    name: &str,
    ignored: &[String],
) -> bool {
    let mut others = docker_compose.clone();
    others
        .services
        .retain(|key, _| key.as_str() == name || !ignored.contains(key));
    service_still_referenced(&others, name)
}

/// True when another compose service depends on `name` or addresses it by
/// host (`redis://redis:6379`, `http://minio:9000`).
pub(crate) fn service_still_referenced(docker_compose: &DockerCompose, name: &str) -> bool {
    if !docker_compose.services.contains_key(name) {
        return false;
    }
    let host = format!("//{name}:");
    docker_compose
        .services
        .iter()
        .filter(|(key, _)| key.as_str() != name)
        .any(|(_, service)| {
            service
                .depends_on
                .as_ref()
                .is_some_and(|deps| deps.contains_key(name))
                || service
                    .environment
                    .as_ref()
                    .is_some_and(|env| env.values().any(|value| value.contains(&host)))
        })
}

fn add_base_definition_to_docker_compose(
    app_name: &str,
    name: &str,
    docker_compose_path: &PathBuf,
    docker_compose_string: Option<String>,
) -> Result<(DockerCompose, i32, IndexMap<String, String>)> {
    let mut docker_compose: DockerCompose =
        if let Some(inner_docker_compose_string) = docker_compose_string {
            from_str(&inner_docker_compose_string)
                .with_context(|| ERROR_FAILED_TO_PARSE_DOCKER_COMPOSE)?
        } else {
            from_str(
                &read_to_string(docker_compose_path)
                    .with_context(|| ERROR_FAILED_TO_READ_DOCKER_COMPOSE)?,
            )
            .with_context(|| ERROR_FAILED_TO_PARSE_DOCKER_COMPOSE)?
        };

    let network_name = format!("{}-network", app_name);
    if !docker_compose.networks.contains_key(&network_name) {
        docker_compose.networks.insert(
            network_name.clone(),
            DockerNetwork {
                name: network_name,
                driver: "bridge".to_string(),
                ..Default::default()
            },
        );
    }

    let mut port_number = 8000 - 1;
    for (_, value) in docker_compose.services.iter() {
        if let Some(ports) = &value.ports {
            for port in ports {
                if let Some(num) = compose_host_port(port) {
                    if num >= 8000 && num < 9000 && num > port_number && num != 8889 {
                        port_number = num;
                    }
                }
            }
        }
    }

    port_number += 1;

    let mut environment = IndexMap::new();
    environment.insert("NODE_ENV".to_string(), "development".to_string());
    environment.insert("HOST".to_string(), "0.0.0.0".to_string());
    environment.insert("PROTOCOL".to_string(), "http".to_string());
    environment.insert("PORT".to_string(), port_number.to_string());
    environment.insert("VERSION".to_string(), "v1".to_string());
    environment.insert("DOCS_PATH".to_string(), "/docs".to_string());
    environment.insert(
        "OTEL_EXPORTER_OTLP_ENDPOINT".to_string(),
        "http://otel-collector:4318".to_string(),
    );
    environment.insert(
        "OTEL_SERVICE_NAME".to_string(),
        format!("{}-{}", app_name, name),
    );

    Ok((docker_compose, port_number, environment))
}

fn create_base_service(
    app_name: &str,
    component_name: &str,
    runtime: &str,
    database: &Option<String>,
    is_cache_enabled: bool,
    is_s3_enabled: bool,
    is_in_memory_database: bool,
    port_number: Option<i32>,
    environment: IndexMap<String, String>,
    volumes: Vec<String>,
    container_name_suffix: Option<&str>,
    entrypoint_command: &str,
    additional_depends_on: Vec<String>,
    context_path: &PathBuf,
) -> DockerService {
    let mut depends_on = vec![];

    if is_cache_enabled {
        depends_on.push("redis".to_string());
    }
    if is_s3_enabled {
        depends_on.push("minio".to_string());
    }
    if !is_in_memory_database && database.is_some() {
        depends_on.push(database.clone().unwrap());
    }

    depends_on.extend(additional_depends_on);

    DockerService {
        hostname: Some(component_name.to_string()),
        container_name: Some(format!(
            "{}-{}-{}{}",
            app_name,
            component_name,
            runtime,
            container_name_suffix.map_or_else(|| "".to_string(), |suffix| format!("-{}", suffix))
        )),
        restart: Some(Restart::Always),
        build: Some(DockerBuild {
            context: context_path.to_string_lossy().to_string(),
            dockerfile: format!("./Dockerfile"),
            ..Default::default()
        }),
        // Docker image repository names must be lowercase. The on-disk module dir
        // (and hostname/working_dir) keep the raw component_name, but the image tag
        // is kebab-cased so camelCase module names (e.g. "labPanel") don't produce
        // an invalid tag like "app-labPanel-node:latest".
        image: Some(format!(
            "{}-{}-{}:latest",
            app_name.to_case(Case::Kebab),
            component_name.to_case(Case::Kebab),
            runtime
        )),
        environment: Some(environment),
        depends_on: if depends_on.len() > 0 {
            Some(
                depends_on
                    .into_iter()
                    .map(|service_name| {
                        (
                            service_name,
                            DependsOn {
                                condition: DependencyCondition::ServiceStarted,
                                ..Default::default()
                            },
                        )
                    })
                    .collect(),
            )
        } else {
            None
        },
        ports: if let Some(port_number) = port_number {
            Some(vec![format!("{}:{}", port_number, port_number)])
        } else {
            None
        },
        networks: Some(vec![format!("{}-network", app_name)]),
        volumes: Some(volumes),
        working_dir: Some(format!("/{}/{}", app_name, component_name)),
        entrypoint: Some(Command::Multiple(vec![
            match runtime {
                "node" => "pnpm".to_string(),
                "bun" => "bun".to_string(),
                _ => unreachable!(),
            },
            "run".to_string(),
            entrypoint_command.to_string(),
        ])),
        healthcheck: if let Some(port_number) = port_number {
            Some(Healthcheck {
                test: HealthTest::List(vec![
                    "CMD".to_string(),
                    "curl".to_string(),
                    "-f".to_string(),
                    format!("http://localhost:{}/health", port_number),
                ]),
                interval: "30s".to_string(),
                timeout: "10s".to_string(),
                retries: 3,
                start_period: "40s".to_string(),
                additional_properties: IndexMap::new(),
            })
        } else {
            None
        },
        ..Default::default()
    }
}

fn add_iam_environment_variables_to_docker_compose(
    _app_name: &str,
    service_name: &str,
    port_number: i32,
    projects: Vec<ProjectEntry>,
    docker_compose: &DockerCompose,
    environment: &mut IndexMap<String, String>,
    hmac_secret: &str,
) -> Result<()> {
    // A project literally named "iam" only carries a `variant` when it came from the real
    // `iam-base`/`iam-better-auth` module preset. A plain custom service happens to be named
    // "iam" has no variant — skip IAM wiring entirely (including the HMAC secret, which it has
    // no use for) instead of panicking; it isn't a real auth module.
    let Some(iam_project_variant) = projects
        .iter()
        .find(|project| project.name == "iam")
        .and_then(|project| project.variant.as_ref())
        .and_then(|variant| variant.parse::<Module>().ok())
    else {
        return Ok(());
    };

    environment.insert("HMAC_SECRET_KEY".to_string(), hmac_secret.to_string());

    let iam_port = if service_name == "iam" {
        port_number
    } else {
        docker_compose
            .services
            .get("iam")
            .unwrap()
            .ports
            .as_ref()
            .unwrap()[0]
            .split(":")
            .next()
            .unwrap()
            .parse::<i32>()
            .unwrap()
    };

    environment.insert(
        "JWKS_PUBLIC_KEY_URL".to_string(),
        match iam_project_variant {
            // Both serve Better Auth's JWKS route (iam-base since its FIPS auth).
            Module::BaseIam | Module::BetterAuthIam => {
                format!("http://iam:{}/api/auth/jwks", iam_port)
            }
            _ => "replace-with-jwks-public-key-url".to_string(),
        },
    );

    Ok(())
}

pub(crate) fn add_service_definition_to_docker_compose(
    manifest_data: &ServiceManifestData,
    base_path: &Path,
    docker_compose_string: Option<String>,
) -> Result<String> {
    let docker_compose_path = if let Some(docker_compose_path) = &manifest_data.docker_compose_path
    {
        &base_path.join(docker_compose_path)
    } else {
        &base_path.join("docker-compose.yaml")
    };

    let context_path = get_relative_context_path(
        &manifest_data.docker_compose_path,
        &manifest_data.modules_path,
    );

    let (mut docker_compose, port_number, mut environment) = add_base_definition_to_docker_compose(
        &manifest_data.app_name,
        &manifest_data.service_name,
        docker_compose_path,
        docker_compose_string,
    )?;

    // Field-encrypted persistence (core 3.x) refuses to start without the app key ring.
    if !manifest_data.generated_encryption_key.is_empty() {
        environment.insert(
            "ENCRYPTION_KEY".to_string(),
            manifest_data.generated_encryption_key.clone(),
        );
    }
    // Registrations require HMAC_SECRET_KEY (internal request signing) in every service.
    if !manifest_data.generated_hmac_secret.is_empty() {
        environment.insert(
            "HMAC_SECRET_KEY".to_string(),
            manifest_data.generated_hmac_secret.clone(),
        );
    }
    if manifest_data.is_better_auth {
        environment.insert(
            "BETTER_AUTH_SECRET".to_string(),
            manifest_data.generated_better_auth_secret.clone(),
        );
        environment.insert("BETTER_AUTH_BASE_PATH".to_string(), "/api/auth".to_string());
        environment.insert(
            "CORS_ORIGINS".to_string(),
            "http://localhost:3001".to_string(),
        );
    }
    if manifest_data.is_stripe {
        environment.insert(
            "STRIPE_API_KEY".to_string(),
            "replace-with-stripe-api-key".to_string(),
        );
        environment.insert(
            "STRIPE_WEBHOOK_SECRET".to_string(),
            "replace-with-stripe-webhook-secret".to_string(),
        );
    }
    if manifest_data.is_twilio {
        environment.insert(
            "TWILIO_ACCOUNT_SID".to_string(),
            "replace-with-twilio-account-sid".to_string(),
        );
        environment.insert(
            "TWILIO_AUTH_TOKEN".to_string(),
            "replace-with-twilio-auth-token".to_string(),
        );
        environment.insert(
            "TWILIO_FROM_NUMBER".to_string(),
            "replace-with-twilio-from-number".to_string(),
        );
    }

    // The IAM module itself needs its HMAC secret and JWKS URL too.
    if manifest_data.is_iam_configured || manifest_data.is_iam {
        add_iam_environment_variables_to_docker_compose(
            &manifest_data.app_name,
            &manifest_data.service_name,
            port_number,
            manifest_data.projects.clone(),
            &docker_compose,
            &mut environment,
            &manifest_data.generated_hmac_secret,
        )?;
    }

    // Provision a redis service whenever the service actually wires a Redis cache, not only
    // when redis infra was explicitly requested. The service registrations template uses
    // RedisTtlCache when `is_request_cache_needed` (= is_cache_enabled || is_iam_configured ||
    // is_billing_configured), so an iam/billing app's service depends on redis at runtime even
    // without `-i redis`. Gating compose provisioning on `is_cache_enabled` alone left those
    // services pointed at a `redis://redis` host that was never provisioned -> ENOTFOUND and
    // hung requests on first cache use.
    if manifest_data.is_request_cache_needed {
        add_redis_to_docker_compose(
            &manifest_data.app_name,
            &mut docker_compose,
            &mut environment,
            0,
        )
        .with_context(|| {
            format!(
                "{} Tried to add Redis to docker compose",
                ERROR_FAILED_TO_ADD_PROJECT_METADATA_TO_DOCKER_COMPOSE
            )
        })?;
    }

    if manifest_data.is_s3_enabled {
        add_s3_to_docker_compose(
            &manifest_data.app_name,
            &manifest_data.service_name,
            &mut docker_compose,
            &mut environment,
        )
        .with_context(|| {
            format!(
                "{} Tried to add S3 to docker compose",
                ERROR_FAILED_TO_ADD_PROJECT_METADATA_TO_DOCKER_COMPOSE
            )
        })?;
    }

    add_database_to_docker_compose(
        &ManifestData::Service(manifest_data),
        &mut docker_compose,
        &mut environment,
    )
    .with_context(|| {
        format!(
            "{} Tried to add database to docker compose",
            ERROR_FAILED_TO_ADD_PROJECT_METADATA_TO_DOCKER_COMPOSE
        )
    })?;

    let volumes = vec![
        format!(
            "{}/{}:/{}/{}",
            context_path.to_string_lossy(),
            manifest_data.service_name,
            manifest_data.app_name,
            manifest_data.service_name
        ),
        format!(
            "/{}/{}/dist",
            manifest_data.app_name, manifest_data.service_name
        ),
        format!(
            "/{}/{}/node_modules",
            manifest_data.app_name, manifest_data.service_name
        ),
        format!("/{}/core/node_modules", manifest_data.app_name),
        format!("/{}/monitoring/node_modules", manifest_data.app_name),
        format!("/{}/client-sdk/node_modules", manifest_data.app_name),
        format!("/{}/node_modules", manifest_data.app_name),
    ];

    let service_name = manifest_data.service_name.clone();
    if !docker_compose.services.contains_key(&service_name) {
        docker_compose.services.insert(
            service_name.clone(),
            create_base_service(
                &manifest_data.app_name,
                &manifest_data.service_name,
                &manifest_data.runtime,
                &manifest_data
                    .is_database_enabled
                    .then(|| manifest_data.database.clone()),
                manifest_data.is_cache_enabled,
                manifest_data.is_s3_enabled,
                manifest_data.is_in_memory_database,
                Some(port_number),
                environment.clone(),
                volumes.clone(),
                None,
                "dev",
                vec![],
                &context_path,
            ),
        );
    }

    // A module that ships a worker needs it running as its own container, the
    // same way init/worker.rs emits one. Without this `docker compose up`
    // starts the API alone: order events pile up in Redis, inventory is never
    // adjusted, and nothing reports an error — the store just quietly stops
    // decrementing stock.
    if manifest_data.ships_worker {
        let worker_service_name = format!("{}-worker", manifest_data.service_name);
        if !docker_compose.services.contains_key(&worker_service_name) {
            docker_compose.services.insert(
                worker_service_name,
                create_base_service(
                    &manifest_data.app_name,
                    &manifest_data.service_name,
                    &manifest_data.runtime,
                    &manifest_data
                        .is_database_enabled
                        .then(|| manifest_data.database.clone()),
                    manifest_data.is_cache_enabled,
                    manifest_data.is_s3_enabled,
                    manifest_data.is_in_memory_database,
                    None,
                    environment,
                    volumes,
                    Some("worker"),
                    "dev:worker",
                    vec![service_name],
                    &context_path,
                ),
            );
        }
    }

    route_typescript_dockerfiles(base_path, docker_compose_path, &mut docker_compose);
    Ok(to_string(&docker_compose)
        .with_context(|| ERROR_FAILED_TO_ADD_PROJECT_METADATA_TO_DOCKER_COMPOSE)?)
}

/// Use the mixed application's named TypeScript sibling without changing the
/// build context. A context-local Dockerfile remains an explicit customization.
pub(crate) fn route_typescript_dockerfiles(
    root: &Path,
    compose_path: &Path,
    compose: &mut DockerCompose,
) {
    let sibling = root.join("Dockerfile.typescript");
    if !sibling.is_file() {
        return;
    }
    let Ok(sibling) = sibling.canonicalize() else {
        return;
    };
    let base = compose_path.parent().unwrap_or(root);
    for service in compose.services.values_mut() {
        let Some(build) = service.build.as_mut() else {
            continue;
        };
        if !matches!(build.dockerfile.as_str(), "Dockerfile" | "./Dockerfile") {
            continue;
        }
        let context = base.join(&build.context);
        if context.join("Dockerfile").exists() {
            continue;
        }
        let Ok(context) = context.canonicalize() else {
            continue;
        };
        if let Some(relative) = pathdiff::diff_paths(&sibling, &context) {
            build.dockerfile = relative.to_string_lossy().into_owned();
        }
    }
}

fn get_relative_context_path(
    docker_compose_path: &Option<String>,
    modules_path: &String,
) -> PathBuf {
    let context_rel = if let Some(raw) = docker_compose_path {
        let compose_dir = Path::new(raw).parent().unwrap_or(Path::new(""));
        let depth = compose_dir
            .components()
            .filter(|component| !matches!(component, std::path::Component::CurDir))
            .count();
        let mut up = PathBuf::new();
        for _ in 0..depth {
            up.push("..");
        }
        // Short-form Compose binds require an explicit relative-path prefix.
        // A root-level custom Compose filename otherwise produces a named volume.
        if up.as_os_str().is_empty() {
            up.push(".");
        }
        up
    } else {
        PathBuf::from(".")
    };
    context_rel.join(&modules_path)
}

pub(crate) fn add_worker_definition_to_docker_compose(
    manifest_data: &WorkerManifestData,
    app_root_path: &Path,
    docker_compose_string: Option<String>,
) -> Result<String> {
    let docker_compose_path = if let Some(docker_compose_path) = &manifest_data.docker_compose_path
    {
        &app_root_path.join(docker_compose_path)
    } else {
        &app_root_path.join("docker-compose.yaml")
    };

    let context_path = get_relative_context_path(
        &manifest_data.docker_compose_path,
        &manifest_data.modules_path,
    );

    let (mut docker_compose, port_number, mut environment) = add_base_definition_to_docker_compose(
        &manifest_data.app_name,
        &manifest_data.worker_name,
        docker_compose_path,
        docker_compose_string,
    )?;
    if !manifest_data.generated_encryption_key.is_empty() {
        environment.insert(
            "ENCRYPTION_KEY".to_string(),
            manifest_data.generated_encryption_key.clone(),
        );
    }
    // Registrations require HMAC_SECRET_KEY (internal request signing) in every worker.
    if !manifest_data.generated_hmac_secret.is_empty() {
        environment.insert(
            "HMAC_SECRET_KEY".to_string(),
            manifest_data.generated_hmac_secret.clone(),
        );
    }

    environment.insert(
        "QUEUE_NAME".to_string(),
        format!(
            "{}-{}-dev",
            &manifest_data.app_name, &manifest_data.worker_name
        ),
    );

    if manifest_data.is_cache_enabled {
        add_redis_to_docker_compose(
            &manifest_data.app_name,
            &mut docker_compose,
            &mut environment,
            manifest_data.redis_partition,
        )
        .with_context(|| ERROR_FAILED_TO_ADD_PROJECT_METADATA_TO_DOCKER_COMPOSE)?;
    } else if manifest_data.is_database_enabled {
        add_database_to_docker_compose(
            &ManifestData::Worker(manifest_data),
            &mut docker_compose,
            &mut environment,
        )
        .with_context(|| ERROR_FAILED_TO_ADD_PROJECT_METADATA_TO_DOCKER_COMPOSE)?;
    } else if manifest_data.is_kafka_enabled {
        add_kafka_to_docker_compose(
            &manifest_data.app_name,
            &manifest_data.worker_name,
            &mut docker_compose,
            &mut environment,
        )
        .with_context(|| ERROR_FAILED_TO_ADD_PROJECT_METADATA_TO_DOCKER_COMPOSE)?;
    }

    if manifest_data.is_iam_configured {
        add_iam_environment_variables_to_docker_compose(
            &manifest_data.app_name,
            &manifest_data.worker_name,
            port_number,
            manifest_data.projects.clone(),
            &docker_compose,
            &mut environment,
            &manifest_data.generated_hmac_secret,
        )?;
    }

    let volumes = vec![
        format!(
            "{}/{}:/{}/{}",
            context_path.to_string_lossy(),
            manifest_data.worker_name,
            manifest_data.app_name,
            manifest_data.worker_name
        ),
        format!(
            "/{}/{}/dist",
            manifest_data.app_name, manifest_data.worker_name
        ),
        format!(
            "/{}/{}/node_modules",
            manifest_data.app_name, manifest_data.worker_name
        ),
        format!("/{}/core/node_modules", manifest_data.app_name),
        format!("/{}/node_modules", manifest_data.app_name),
    ];

    let server_service_name = format!("{}-server", manifest_data.worker_name);
    if !docker_compose.services.contains_key(&server_service_name) {
        docker_compose.services.insert(
            server_service_name.clone(),
            create_base_service(
                &manifest_data.app_name,
                &manifest_data.worker_name,
                &manifest_data.runtime,
                &manifest_data.database,
                manifest_data.is_cache_enabled,
                false,
                manifest_data.is_in_memory_database,
                Some(port_number),
                environment.clone(),
                volumes.clone(),
                Some("server"),
                "dev:server",
                vec![],
                &context_path,
            ),
        );
    }

    let worker_service_name = format!("{}-worker", manifest_data.worker_name);
    if !docker_compose.services.contains_key(&worker_service_name) {
        let mut worker_dependencies = vec![server_service_name.clone()];

        if manifest_data.is_kafka_enabled {
            worker_dependencies.push("kafka-init".to_string());
        }

        let mut worker_service = create_base_service(
            &manifest_data.app_name,
            &manifest_data.worker_name,
            &manifest_data.runtime,
            &manifest_data.database,
            manifest_data.is_cache_enabled,
            false,
            manifest_data.is_in_memory_database,
            None,
            environment.clone(),
            volumes.clone(),
            Some("worker"),
            "dev:worker",
            worker_dependencies,
            &context_path,
        );

        if manifest_data.is_kafka_enabled {
            if let Some(ref mut depends_on) = worker_service.depends_on {
                if let Some(kafka_init_dep) = depends_on.get_mut("kafka-init") {
                    kafka_init_dep.condition = DependencyCondition::ServiceCompletedSuccessfully;
                }
            }
        }

        docker_compose
            .services
            .insert(worker_service_name.clone(), worker_service);
    }

    route_typescript_dockerfiles(app_root_path, docker_compose_path, &mut docker_compose);
    Ok(to_string(&docker_compose)
        .with_context(|| ERROR_FAILED_TO_ADD_PROJECT_METADATA_TO_DOCKER_COMPOSE)?)
}

fn is_valid_docker_compose(compose: &DockerCompose) -> bool {
    if compose.services.is_empty() {
        return false;
    }

    let has_docker_service_fields = compose.services.values().any(|service| {
        service.image.is_some()
            || service.build.is_some()
            || service.container_name.is_some()
            || service.ports.is_some()
            || service.environment.is_some()
            || service.volumes.is_some()
            || service.depends_on.is_some()
    });

    if !has_docker_service_fields {
        return false;
    }

    if compose.additional_entries.contains_key("lockfileVersion")
        || compose.additional_entries.contains_key("packages")
        || compose.additional_entries.contains_key("dependencies")
    {
        return false;
    }

    if compose.additional_entries.contains_key("apiVersion")
        || compose.additional_entries.contains_key("kind")
        || compose.additional_entries.contains_key("metadata")
        || compose.additional_entries.contains_key("spec")
    {
        return false;
    }

    if compose.additional_entries.contains_key("openapi")
        || compose.additional_entries.contains_key("swagger")
        || compose.additional_entries.contains_key("info")
        || compose.additional_entries.contains_key("paths")
    {
        return false;
    }

    if compose.additional_entries.contains_key("name")
        && (compose.additional_entries.contains_key("on")
            || compose.additional_entries.contains_key("jobs"))
    {
        return false;
    }

    if compose.additional_entries.contains_key("stages")
        || compose.additional_entries.contains_key("pipeline")
        || compose.additional_entries.contains_key("workflows")
    {
        return false;
    }

    true
}

fn should_skip_file(file_name: &str, path: &Path) -> bool {
    if file_name.contains("lock") || file_name.contains("package") {
        return true;
    }

    if file_name.starts_with('.') {
        return true;
    }

    let excluded_patterns = [
        "openapi",
        "swagger",
        "kubernetes",
        "k8s",
        "helm",
        "chart",
        "deployment",
        "service",
        "ingress",
        "config",
        "ci",
        "gitlab",
        "circleci",
        "travis",
        "azure-pipelines",
        "buildkite",
        "cloudbuild",
    ];

    if excluded_patterns
        .iter()
        .any(|pattern| file_name.to_lowercase().contains(pattern))
    {
        return true;
    }

    if let Some(path_str) = path.to_str() {
        let excluded_dirs = [
            ".github",
            ".gitlab",
            ".circleci",
            "kubernetes",
            "k8s",
            "helm",
            ".forklaunch/openapi",
            "docs",
            "documentation",
        ];

        if excluded_dirs.iter().any(|dir| path_str.contains(dir)) {
            return true;
        }
    }

    false
}

fn count_dockerfiles(base_path: &Path) -> usize {
    WalkDir::new(base_path)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .filter(|e| {
            let file_name = e.file_name().to_string_lossy();
            file_name == "Dockerfile"
                || file_name.starts_with("Dockerfile.")
                || file_name.ends_with(".dockerfile")
        })
        .count()
}

pub(crate) fn find_docker_compose_path(base_path: &Path) -> Option<String> {
    let dockerfile_count = count_dockerfiles(base_path);
    if dockerfile_count > 1 {
        return None;
    }

    for entry in WalkDir::new(base_path)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
    {
        let file_name = entry.file_name().to_string_lossy();

        if should_skip_file(&file_name, entry.path()) {
            continue;
        }

        if file_name == "docker-compose.yml" || file_name == "docker-compose.yaml" {
            if let Ok(contents) = read_to_string(entry.path()) {
                if let Ok(compose) = from_str::<DockerCompose>(&contents) {
                    if is_valid_docker_compose(&compose) {
                        let relative_path =
                            entry.path().strip_prefix(base_path).unwrap_or(entry.path());
                        return Some(relative_path.to_string_lossy().to_string());
                    }
                }
            }
        }

        if file_name.ends_with(".yml") || file_name.ends_with(".yaml") {
            if let Ok(contents) = read_to_string(entry.path()) {
                if let Ok(compose) = from_str::<DockerCompose>(&contents) {
                    if is_valid_docker_compose(&compose) {
                        let relative_path =
                            entry.path().strip_prefix(base_path).unwrap_or(entry.path());
                        return Some(relative_path.to_string_lossy().to_string());
                    }
                }
            }
        }
    }

    None
}

const IN_MEMORY_DATABASE_DOCKERFILE_ADDENDUM: &str = "
# Install sqlite dependencies
RUN apk add --no-cache python3 py3-pip make build-base sqlite-dev
RUN pip install setuptools --break-system-packages
";

pub(crate) fn update_dockerfile_contents(
    dockerfile_contents: &str,
    runtime: &Runtime,
    is_in_memory_database: bool,
) -> Result<String> {
    let mut final_copy_line: i32 = -1;
    if runtime == &Runtime::Node
        && is_in_memory_database
        && !dockerfile_contents.contains(IN_MEMORY_DATABASE_DOCKERFILE_ADDENDUM)
    {
        for (index, line) in dockerfile_contents.lines().enumerate() {
            if line.contains("COPY") {
                final_copy_line = index.try_into().unwrap();
                break;
            }
        }
    }

    let mut new_dockerfile_contents = dockerfile_contents.lines().collect::<Vec<&str>>();
    if final_copy_line != -1 {
        new_dockerfile_contents.insert(
            final_copy_line.try_into().unwrap(),
            IN_MEMORY_DATABASE_DOCKERFILE_ADDENDUM,
        );
    }

    Ok(new_dockerfile_contents.join("\n"))
}

/// Synchronize docker-compose environment sections with env vars discovered from code scanning.
///
/// For each service/worker in docker-compose that maps to a known project,
/// adds only the env vars that the project actually uses in its code.
/// New vars are added with empty string values so the user can fill them in.
pub(crate) fn sync_docker_compose_env_vars(
    docker_compose: &mut DockerCompose,
    project_env_vars: &HashMap<String, Vec<super::ast::infrastructure::env::EnvVarUsage>>,
    manifest: &ApplicationManifestData,
    modules_path: &std::path::Path,
    stdout: &mut StandardStream,
) -> Result<bool> {
    use crate::core::env_defaults::{
        EnvContext, ExistingEnvValues, find_existing_hmac_secret, resolve_env_var_default,
    };

    let mut changes_made = false;

    // Collect existing env values for majority-value resolution
    let existing_values = ExistingEnvValues::collect(modules_path);

    // Find existing HMAC secret for consistency
    let existing_hmac_secret = find_existing_hmac_secret(modules_path);
    let hmac_secret_for_sync = existing_hmac_secret.unwrap_or_else(|| {
        let mut bytes = vec![0u8; 32];
        getrandom::fill(&mut bytes).expect("Failed to generate random bytes");
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &bytes)
    });

    let project_types: HashMap<String, super::manifest::ProjectType> = manifest
        .projects
        .iter()
        .map(|p| (p.name.clone(), p.r#type.clone()))
        .collect();

    // For each docker-compose service, figure out which project it corresponds to
    let service_keys: Vec<String> = docker_compose.services.keys().cloned().collect();

    for service_key in &service_keys {
        // Determine the project name this service corresponds to
        let project_name = if project_types.contains_key(service_key) {
            Some(service_key.clone())
        } else {
            // Check worker aliases: "foo-worker" -> "foo", "foo-service" -> "foo"
            let mut found = None;
            for suffix in &["-worker", "-service", "-server"] {
                if let Some(base) = service_key.strip_suffix(suffix) {
                    if project_types.contains_key(base) {
                        found = Some(base.to_string());
                        break;
                    }
                }
            }
            found
        };

        let Some(project_name) = project_name else {
            continue;
        };

        let context = EnvContext::DockerCompose {
            service_key,
            project_name: &project_name,
        };

        let service = docker_compose.services.get_mut(service_key).unwrap();
        let environment = service.environment.get_or_insert_with(IndexMap::new);

        let mut added_vars = Vec::new();

        // Only add env vars that this project actually uses in its code
        if let Some(env_vars) = project_env_vars.get(&project_name) {
            for env_var in env_vars {
                if !environment.contains_key(&env_var.var_name) {
                    let default_value = resolve_env_var_default(
                        &env_var.var_name,
                        manifest,
                        &context,
                        Some(&hmac_secret_for_sync),
                        &existing_values,
                    )
                    .unwrap_or_default();
                    environment.insert(env_var.var_name.clone(), default_value);
                    added_vars.push(env_var.var_name.clone());
                }
            }
        }

        if !added_vars.is_empty() {
            added_vars.sort();
            changes_made = true;
            log_info!(
                stdout,
                "Added {} env var(s) to docker-compose service '{}': {}",
                added_vars.len(),
                service_key,
                added_vars.join(", ")
            );
        }
    }

    Ok(changes_made)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        constants::Runtime,
        core::manifest::{ProjectEntry, ProjectType, application::ApplicationManifestData},
    };

    const STRUCTURED_SERVICE: &str = r#"
image: fixture/service
build:
  context: .
  dockerfile: Dockerfile
  args: { MODE: test }
  secrets: [build-secret]
networks:
  demo-network:
    aliases: [custom-alias]
    ipv4_address: 172.30.0.8
ports:
  - name: control
    target: 8080
    published: "8000"
    host_ip: 127.0.0.1
    protocol: tcp
    app_protocol: http
    mode: host
  - "9000:9000"
volumes:
  - type: bind
    source: ./demo-data
    target: /data
    read_only: true
    bind: { create_host_path: false, propagation: rprivate }
depends_on:
  database: { condition: service_healthy, required: false, restart: true }
"#;

    #[test]
    fn structured_compose_fields_round_trip_without_losing_options() {
        let mut service: DockerService = from_str(STRUCTURED_SERVICE).unwrap();
        let before: Value = from_str(STRUCTURED_SERVICE).unwrap();
        assert_eq!(serde_yml::to_value(&service).unwrap(), before);
        service
            .environment
            .get_or_insert_with(Default::default)
            .insert("ADDED".into(), "setting".into());
        service
            .networks
            .as_mut()
            .unwrap()
            .push("other-network".into());
        service.ports.as_mut().unwrap().push("9001:9001".into());
        service
            .volumes
            .as_mut()
            .unwrap()
            .push("./extra:/extra:ro".into());
        let after = serde_yml::to_value(service).unwrap();
        assert_eq!(
            after["networks"]["demo-network"],
            before["networks"]["demo-network"]
        );
        assert_eq!(after["ports"][0], before["ports"][0]);
        assert_eq!(after["volumes"][0], before["volumes"][0]);
        assert_eq!(after["depends_on"], before["depends_on"]);
        assert_eq!(after["build"], before["build"]);
    }

    #[test]
    fn app_rename_retains_network_and_mount_options() {
        let mut service: DockerService = from_str(STRUCTURED_SERVICE).unwrap();
        service.structured_fields = service.renamed_structured_fields("demo", "renamed");
        for field in [&mut service.networks, &mut service.volumes] {
            for value in field.as_mut().unwrap() {
                *value = value.replace("demo", "renamed");
            }
        }
        let after = serde_yml::to_value(service).unwrap();
        assert_eq!(
            after["networks"]["renamed-network"]["aliases"][0].as_str(),
            Some("custom-alias")
        );
        assert_eq!(
            after["volumes"][0]["source"].as_str(),
            Some("./renamed-data")
        );
        assert_eq!(
            after["volumes"][0]["bind"]["create_host_path"].as_bool(),
            Some(false)
        );
    }

    #[test]
    fn short_dependencies_can_gain_an_owned_dependency() {
        let mut service: DockerService =
            from_str("image: fixture\ndepends_on: [database]\n").unwrap();
        service
            .depends_on
            .as_mut()
            .unwrap()
            .insert("gateway-mock".into(), DependsOn::default());
        let after = serde_yml::to_value(service).unwrap();
        assert_eq!(
            after["depends_on"]["database"]["condition"].as_str(),
            Some("service_started")
        );
        assert!(
            after["depends_on"]
                .as_mapping()
                .unwrap()
                .contains_key(Value::String("gateway-mock".into()))
        );
    }

    #[test]
    fn host_port_allocation_handles_addresses_protocols_and_ranges() {
        for (value, expected) in [
            ("8000:8080", 8000),
            ("127.0.0.1:8001:8080/tcp", 8001),
            ("[::1]:8002:8080/udp", 8002),
            ("8003-8010:8080-8087", 8010),
            ("8080", 8080),
        ] {
            assert_eq!(compose_host_port(value), Some(expected));
        }
    }

    #[test]
    fn test_add_iam_environment_variables_skips_gracefully_when_iam_project_has_no_variant() {
        // A plain custom service that merely happens to be named "iam" (not scaffolded via
        // the `iam-base`/`iam-better-auth` module preset) has no `variant`. This must not
        // panic — it should just skip IAM wiring for the caller.
        let projects = vec![ProjectEntry {
            r#type: ProjectType::Service,
            name: "iam".to_string(),
            description: "a plain custom service named iam".to_string(),
            variant: None,
            resources: None,
            routers: None,
            metadata: None,
            serves: None,
        }];
        let docker_compose = DockerCompose {
            version: None,
            volumes: IndexMap::new(),
            networks: IndexMap::new(),
            services: IndexMap::new(),
            additional_entries: HashMap::new(),
        };
        let mut environment = IndexMap::new();

        let result = add_iam_environment_variables_to_docker_compose(
            "test-app",
            "other-service",
            8000,
            projects,
            &docker_compose,
            &mut environment,
            "hmac-secret",
        );

        assert!(result.is_ok());
        assert!(!environment.contains_key("JWKS_PUBLIC_KEY_URL"));
        assert!(!environment.contains_key("HMAC_SECRET_KEY"));
    }

    /// Minimal manifest for exercising `add_otel_to_docker_compose`.
    fn otel_test_manifest() -> ApplicationManifestData {
        ApplicationManifestData {
            id: "test-id".to_string(),
            cli_version: "1.0.0".to_string(),
            app_name: "testapp".to_string(),
            camel_case_app_name: "testapp".to_string(),
            pascal_case_app_name: "Testapp".to_string(),
            kebab_case_app_name: "testapp".to_string(),
            title_case_app_name: "Testapp".to_string(),
            modules_path: "src/modules".to_string(),
            docker_compose_path: None,
            dockerfile: None,
            git_repository: None,
            runtime: "node".to_string(),
            formatter: "prettier".to_string(),
            linter: "eslint".to_string(),
            validator: "zod".to_string(),
            http_framework: "express".to_string(),
            test_framework: None,
            app_description: "Test app".to_string(),
            author: "Test".to_string(),
            license: "MIT".to_string(),
            projects: Vec::<ProjectEntry>::new(),
            project_peer_topology: HashMap::new(),
            database: "postgresql".to_string(),
            is_postgres: true,
            is_sqlite: false,
            is_mysql: false,
            is_mariadb: false,
            is_better_sqlite: false,
            is_libsql: false,
            is_mssql: false,
            is_mongo: false,
            is_in_memory_database: false,
            is_eslint: true,
            is_biome: false,
            is_oxlint: false,
            is_prettier: true,
            is_express: true,
            is_hyper_express: false,
            is_zod: true,
            is_typebox: false,
            is_bun: false,
            is_node: true,
            is_vitest: false,
            is_jest: false,
            platform_application_id: None,
            platform_organization_id: None,
            framework: None,
            compliance: None,
            language: None,
            application_language: None,
            sdk_targets: Vec::new(),
            cargo_workspace: None,
            contract_artifact_path: None,
            openapi_path: None,
            asyncapi_path: None,
        }
    }

    fn generated_otel_compose() -> DockerCompose {
        let mut compose = DockerCompose::default();
        let manifest = otel_test_manifest();
        add_otel_to_docker_compose("testapp", &mut compose, &manifest).unwrap();
        compose
    }

    fn healthcheck_target(compose: &DockerCompose, service: &str) -> String {
        match &compose
            .services
            .get(service)
            .unwrap_or_else(|| panic!("missing service {service}"))
            .healthcheck
            .as_ref()
            .unwrap_or_else(|| panic!("service {service} has no healthcheck"))
            .test
        {
            HealthTest::List(parts) => parts.join(" "),
            HealthTest::String(cmd) => cmd.clone(),
        }
    }

    fn service_with_image(image: &str) -> DockerService {
        DockerService {
            image: Some(image.to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn test_postgres_image_defaults_to_plain_postgres() {
        assert_eq!(postgres_image(false, None), DEFAULT_POSTGRES_IMAGE);
        assert_eq!(
            postgres_image(false, Some(&service_with_image(DEFAULT_POSTGRES_IMAGE))),
            DEFAULT_POSTGRES_IMAGE
        );
    }

    #[test]
    fn test_postgres_image_uses_pgvector_for_mlse() {
        assert_eq!(postgres_image(true, None), PGVECTOR_POSTGRES_IMAGE);
    }

    /// Adding mlse to an application that already runs plain postgres must
    /// upgrade the shared service, not leave it without the extension.
    #[test]
    fn test_postgres_image_upgrades_existing_plain_postgres_for_mlse() {
        assert_eq!(
            postgres_image(true, Some(&service_with_image(DEFAULT_POSTGRES_IMAGE))),
            PGVECTOR_POSTGRES_IMAGE
        );
    }

    /// The shared service is rewritten whenever any service is added, so a
    /// later non-mlse addition must not downgrade it back to plain postgres.
    #[test]
    fn test_postgres_image_keeps_pgvector_when_a_later_service_is_added() {
        assert_eq!(
            postgres_image(false, Some(&service_with_image(PGVECTOR_POSTGRES_IMAGE))),
            PGVECTOR_POSTGRES_IMAGE
        );
    }

    #[test]
    fn test_pgvector_image_matches_default_postgres_major() {
        // postgres:latest is PostgreSQL 18 on Debian trixie; keep the pgvector
        // tag on the same major and OS so volumes and collations stay valid.
        assert!(PGVECTOR_POSTGRES_IMAGE.ends_with(":pg18-trixie"));
    }

    /// Regression test for the production outage this stack was migrated to
    /// prevent. Production replaced Prometheus with Mimir on port 9090 but left
    /// the load balancer health check on Prometheus's `/-/healthy`, which Mimir
    /// answers with a 404. Every target failed its health check and ECS
    /// crash-looped the task. Nothing local reproduced it, because the local
    /// stack still ran real Prometheus.
    ///
    /// The local stack must therefore run the same engine on the same health
    /// path as production.
    #[test]
    fn test_otel_stack_runs_mimir_on_ready_not_prometheus_on_healthy() {
        let compose = generated_otel_compose();

        // Mimir replaces Prometheus + the Thanos sidecar.
        assert!(
            compose.services.contains_key("mimir"),
            "monitoring stack must run Mimir for metrics"
        );
        assert!(
            !compose.services.contains_key("prometheus"),
            "Prometheus must not come back: production runs Mimir"
        );
        assert!(
            !compose.services.contains_key("thanos-sidecar"),
            "the Thanos sidecar is part of the pre-migration architecture"
        );

        // Mimir and Loki carry no local healthcheck (their images ship no
        // client to run one). If one is ever added it must use /ready.
        for service in ["mimir", "loki", "tempo"] {
            if compose.services[service].healthcheck.is_none() {
                continue;
            }
            let health = healthcheck_target(&compose, service);
            assert!(
                health.contains("/ready"),
                "{service}'s health path must be /ready, got: {health}"
            );
            assert!(
                !health.contains("/-/healthy"),
                "/-/healthy is a Prometheus path; Mimir returns 404 for it. \
                 This exact mismatch caused a production outage. Got: {health}"
            );
        }
        assert!(healthcheck_target(&compose, "tempo").contains("/ready"));
    }

    /// The monitoring images are distroless apart from Grafana: they ship one
    /// binary and no shell, wget or curl. A healthcheck that calls a missing
    /// tool never passes, so `docker compose up --wait` fails and the stack
    /// shows `unhealthy` forever. Each check must run a binary its image has.
    #[test]
    fn test_monitoring_healthchecks_use_binaries_the_images_ship() {
        let compose = generated_otel_compose();
        // service -> executables present in the pinned image.
        let shipped: [(&str, &[&str]); 5] = [
            ("tempo", &["/tempo"]),
            ("loki", &[]),
            ("mimir", &[]),
            ("otel-collector", &[]),
            ("grafana", &["wget", "curl"]),
        ];
        for (service, binaries) in shipped {
            let Some(healthcheck) = compose.services[service].healthcheck.as_ref() else {
                continue;
            };
            let HealthTest::List(parts) = &healthcheck.test else {
                panic!("{service}: healthcheck must be exec form (CMD), not a shell string");
            };
            assert_eq!(
                parts[0], "CMD",
                "{service}: images without a shell need CMD, not CMD-SHELL"
            );
            assert!(
                binaries.contains(&parts[1].as_str()),
                "{service}: healthcheck runs `{}`, which the image does not ship",
                parts[1]
            );
        }
        // Nothing may wait on a service that has no healthcheck.
        for (name, service) in &compose.services {
            for (dependency, condition) in service.depends_on.iter().flatten() {
                if matches!(condition.condition, DependencyCondition::ServiceHealthy) {
                    assert!(
                        compose.services[dependency].healthcheck.is_some(),
                        "{name} waits for {dependency} to be healthy, but it has no healthcheck"
                    );
                }
            }
        }
    }

    /// Metrics reach Mimir via the `prometheus_remote_write` exporter, which
    /// only ships in the `-contrib` collector distribution. The core image
    /// would start and then silently drop every metric.
    #[test]
    fn test_otel_collector_uses_contrib_distribution() {
        let compose = generated_otel_compose();
        let image = compose
            .services
            .get("otel-collector")
            .unwrap()
            .image
            .clone()
            .unwrap();
        assert!(
            image.starts_with("otel/opentelemetry-collector-contrib:"),
            "collector must be the -contrib build, got: {image}"
        );
    }

    /// Floating `:latest` is how the local stack drifted away from production
    /// in the first place, and it is separately why the pinned Tempo config had
    /// stopped parsing. Every monitoring image must carry an explicit tag.
    #[test]
    fn test_monitoring_images_are_pinned() {
        let compose = generated_otel_compose();
        for service in [
            "mimir",
            "loki",
            "tempo",
            "grafana",
            "otel-collector",
            "memcached",
            "minio",
            "minio-init",
        ] {
            let image = compose
                .services
                .get(service)
                .unwrap_or_else(|| panic!("missing service {service}"))
                .image
                .clone()
                .unwrap_or_else(|| panic!("service {service} has no image"));
            assert!(
                image.contains(':'),
                "{service} image must be pinned to a tag, got: {image}"
            );
            assert!(
                !image.ends_with(":latest"),
                "{service} must not float on :latest, got: {image}"
            );
        }
    }

    #[test]
    fn test_update_dockerfile_contents_inserts_addendum_after_last_copy() {
        let dockerfile =
            "FROM node:18-alpine\nCOPY . .\nRUN npm install\nCOPY extra .\nRUN npm run build";
        let runtime = Runtime::Node;
        let is_in_memory_database = true;
        let result =
            update_dockerfile_contents(dockerfile, &runtime, is_in_memory_database).unwrap();
        let lines: Vec<&str> = result.lines().collect();
        assert_eq!(
            lines[2],
            IN_MEMORY_DATABASE_DOCKERFILE_ADDENDUM
                .split('\n')
                .collect::<Vec<&str>>()[1]
                .trim()
        );
        assert_eq!(lines[0], "FROM node:18-alpine");
        assert_eq!(lines[6], "COPY . .");
        assert_eq!(lines[7], "RUN npm install");
        assert_eq!(lines[8], "COPY extra .");
        assert_eq!(lines[9], "RUN npm run build");
    }

    #[test]
    fn test_parse_environment_value_rejects_unsupported_types() {
        use serde_yml::Value;

        // Test that Number type is rejected
        let number_value = Value::Number(42.into());
        let result = parse_environment_value(number_value);
        assert!(result.is_err(), "Number type should be rejected");
        let err = result.unwrap_err();
        assert!(
            err.to_string().contains("parse_environment_value"),
            "Error should reference parse_environment_value"
        );
        assert!(
            err.to_string().contains("Number"),
            "Error should mention the type"
        );

        // Test that Bool type is rejected
        let bool_value = Value::Bool(true);
        let result = parse_environment_value(bool_value);
        assert!(result.is_err(), "Bool type should be rejected");
        let err = result.unwrap_err();
        assert!(
            err.to_string().contains("parse_environment_value"),
            "Error should reference parse_environment_value"
        );
        assert!(
            err.to_string().contains("Bool"),
            "Error should mention the type"
        );
    }

    #[test]
    fn test_parse_environment_value_supports_valid_types() {
        use serde_yml::Value;

        // Test Null
        let result = parse_environment_value(Value::Null);
        assert!(result.is_ok());
        assert!(result.unwrap().is_none());

        // Test String with key=value
        let result = parse_environment_value(Value::String("KEY=value".to_string()));
        assert!(result.is_ok());
        let env = result.unwrap().unwrap();
        assert_eq!(env.get("KEY"), Some(&"value".to_string()));

        // Test Sequence
        let seq = Value::Sequence(vec![
            Value::String("KEY1=value1".to_string()),
            Value::String("KEY2=value2".to_string()),
        ]);
        let result = parse_environment_value(seq);
        assert!(result.is_ok());
        let env = result.unwrap().unwrap();
        assert_eq!(env.get("KEY1"), Some(&"value1".to_string()));
        assert_eq!(env.get("KEY2"), Some(&"value2".to_string()));

        // Test Mapping
        let mut map = serde_yml::Mapping::new();
        map.insert(
            Value::String("KEY".to_string()),
            Value::String("value".to_string()),
        );
        let result = parse_environment_value(Value::Mapping(map));
        assert!(result.is_ok());
        let env = result.unwrap().unwrap();
        assert_eq!(env.get("KEY"), Some(&"value".to_string()));
    }
}

#[cfg(test)]
mod relative_compose_context_tests {
    use super::*;

    #[test]
    fn root_and_nested_compose_paths_keep_bind_mount_prefixes() {
        for compose in [
            None,
            Some("docker-compose.yaml".into()),
            Some("./docker-compose.yaml".into()),
        ] {
            assert_eq!(
                get_relative_context_path(&compose, &"modules".into()).to_string_lossy(),
                "./modules"
            );
        }
        for compose in ["infra/docker-compose.yaml", "./infra/docker-compose.yaml"] {
            assert_eq!(
                get_relative_context_path(&Some(compose.into()), &"modules".into())
                    .to_string_lossy(),
                "../modules"
            );
        }
    }
}
