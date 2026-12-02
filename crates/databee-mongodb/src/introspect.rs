//! Catalog and sample introspection over the official `mongodb` driver. Nothing is written.

use std::collections::BTreeMap;
use std::future::Future;
use std::time::Duration;

use databee_adapter::{AdapterError, IntrospectOptions, Introspection, SchemaIntrospector};
use databee_model::SystemIdGen;
use futures_util::StreamExt;
use mongodb::bson::{Bson, Document, doc};
use mongodb::options::ClientOptions;
use mongodb::{Client, Database};
use serde_json::{Map, Value};

use crate::build::{
    CollectionInput, CollectionKind, DatabaseInput, ReferenceHits, References, Sample, ServerInfo,
    build,
};
use crate::indexes::IndexSpec;
use crate::stats::{ObjStats, reference_candidates};
use crate::{SampleMode, Sampling, Val};

/// Databases that belong to the server.
const SYSTEM_DATABASES: &[&str] = &["admin", "local", "config"];
/// Distinct values per `$in` query when probing references.
const PROBE_CHUNK: usize = 1000;

pub struct MongodbIntrospector {
    client: Client,
    default_database: Option<String>,
    sampling: Sampling,
}

pub(crate) fn query_err(e: impl std::fmt::Display) -> AdapterError {
    AdapterError::Query(e.to_string())
}

/// Connects with `url` (`mongodb://` or `mongodb+srv://`); `password` (if given) replaces
/// the password of the credentials in it. Error messages never contain `password`.
pub(crate) async fn connect_client(
    url: &str,
    password: Option<&str>,
) -> Result<(Client, Option<String>), AdapterError> {
    let scrub = |msg: String| match password {
        Some(p) if !p.is_empty() => msg.replace(p, "***"),
        _ => msg,
    };
    let mut options = ClientOptions::parse(url)
        .await
        .map_err(|e| AdapterError::Connection(scrub(e.to_string())))?;
    if let (Some(p), Some(credential)) = (password, options.credential.as_mut()) {
        credential.password = Some(p.to_owned());
    }
    options.app_name = Some("databee".to_owned());
    options
        .server_selection_timeout
        .get_or_insert(Duration::from_secs(15));
    options
        .connect_timeout
        .get_or_insert(Duration::from_secs(15));
    let default_database = options.default_database.clone();
    let client = Client::with_options(options)
        .map_err(|e| AdapterError::Connection(scrub(e.to_string())))?;
    client
        .database("admin")
        .run_command(doc! {"ping": 1})
        .await
        .map_err(|e| AdapterError::Connection(scrub(e.to_string())))?;
    Ok((client, default_database))
}

impl MongodbIntrospector {
    /// Connects and checks the connection with a ping.
    pub async fn connect(url: &str, password: Option<&str>) -> Result<Self, AdapterError> {
        let (client, default_database) = connect_client(url, password).await?;
        Ok(MongodbIntrospector {
            client,
            default_database,
            sampling: Sampling::default(),
        })
    }

    /// How many documents of each collection are sampled, and which.
    pub fn with_sampling(mut self, sampling: Sampling) -> Self {
        self.sampling = sampling;
        self
    }

    /// Server version string, e.g. `7.0.14`.
    pub async fn server_version(&self) -> Result<String, AdapterError> {
        let info = self
            .client
            .database("admin")
            .run_command(doc! {"buildInfo": 1})
            .await
            .map_err(query_err)?;
        Ok(info.get_str("version").unwrap_or_default().to_owned())
    }
}

impl SchemaIntrospector for MongodbIntrospector {
    fn introspect(
        &self,
        opts: &IntrospectOptions,
    ) -> impl Future<Output = Result<Introspection, AdapterError>> + Send {
        let namespaces = opts.namespaces.clone();
        async move { run(self, namespaces).await }
    }
}

/// Converts a driver value into the value form of the inference.
pub(crate) fn to_val(b: &Bson) -> Val {
    match b {
        Bson::Double(_) => Val::Double,
        Bson::String(_) => Val::String,
        Bson::Array(a) => Val::Array(a.iter().map(to_val).collect()),
        Bson::Document(d) => Val::Doc(d.iter().map(|(k, v)| (k.clone(), to_val(v))).collect()),
        Bson::Boolean(_) => Val::Bool,
        Bson::Null => Val::Null,
        Bson::RegularExpression(_) => Val::Other("regex"),
        Bson::JavaScriptCode(_) => Val::Other("javascript"),
        Bson::JavaScriptCodeWithScope(_) => Val::Other("javascriptWithScope"),
        Bson::Int32(_) => Val::Int32,
        Bson::Int64(_) => Val::Int64,
        Bson::Timestamp(_) => Val::Timestamp,
        Bson::Binary(b) => Val::Binary(u8::from(b.subtype)),
        Bson::ObjectId(id) => Val::ObjectId(id.bytes()),
        Bson::DateTime(_) => Val::Date,
        Bson::Symbol(_) => Val::Other("symbol"),
        Bson::Decimal128(_) => Val::Decimal,
        Bson::Undefined => Val::Other("undefined"),
        Bson::MaxKey => Val::Other("maxKey"),
        Bson::MinKey => Val::Other("minKey"),
        Bson::DbPointer(_) => Val::Other("dbPointer"),
    }
}

fn json_of(b: &Bson) -> Value {
    b.clone().into_relaxed_extjson()
}

fn json_object(d: &Document) -> Map<String, Value> {
    d.iter().map(|(k, v)| (k.clone(), json_of(v))).collect()
}

/// An index direction as an integer (`1`, `-1`), other key types as they are.
fn key_value(b: &Bson) -> Value {
    match b {
        Bson::Int32(n) => Value::from(*n),
        Bson::Int64(n) => Value::from(*n),
        Bson::Double(f) if f.fract() == 0.0 => Value::from(*f as i64),
        other => json_of(other),
    }
}

struct CollectionInfo {
    name: String,
    kind: &'static str,
    options: Document,
}

async fn list_collections(db: &Database) -> Result<Vec<CollectionInfo>, AdapterError> {
    let mut cursor = db
        .run_cursor_command(doc! {"listCollections": 1})
        .await
        .map_err(query_err)?;
    let mut out = Vec::new();
    while let Some(d) = cursor.next().await {
        let d = d.map_err(query_err)?;
        let name = d.get_str("name").unwrap_or_default().to_owned();
        let kind = match d.get_str("type").unwrap_or("collection") {
            "view" => "view",
            "timeseries" => "timeseries",
            _ => "collection",
        };
        out.push(CollectionInfo {
            name,
            kind,
            options: d.get_document("options").cloned().unwrap_or_default(),
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

async fn list_indexes(db: &Database, collection: &str) -> Result<Vec<IndexSpec>, AdapterError> {
    let mut cursor = db
        .run_cursor_command(doc! {"listIndexes": collection})
        .await
        .map_err(query_err)?;
    let mut out = Vec::new();
    while let Some(d) = cursor.next().await {
        let d = d.map_err(query_err)?;
        let keys = d
            .get_document("key")
            .map(|k| k.iter().map(|(p, v)| (p.clone(), key_value(v))).collect())
            .unwrap_or_default();
        let mut options = Map::new();
        for (k, v) in &d {
            if !matches!(k.as_str(), "key" | "name" | "unique") {
                options.insert(k.clone(), json_of(v));
            }
        }
        out.push(IndexSpec {
            name: d.get_str("name").unwrap_or_default().to_owned(),
            keys,
            unique: d.get_bool("unique").unwrap_or(false),
            options,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Reads the sample of a collection into statistics.
async fn sample(
    db: &Database,
    name: &str,
    sampling: Sampling,
) -> Result<(ObjStats, u64, bool), AdapterError> {
    let coll = db.collection::<Document>(name);
    let limit = sampling.size as i64;
    let mut cursor = match sampling.mode {
        SampleMode::First => coll
            .find(doc! {})
            .sort(doc! {"_id": 1})
            .limit(limit)
            .await
            .map_err(query_err)?,
        SampleMode::Random => coll
            .aggregate([
                doc! {"$sample": {"size": limit}},
                doc! {"$sort": {"_id": 1}},
            ])
            .with_type::<Document>()
            .await
            .map_err(query_err)?,
    };
    let mut stats = ObjStats::default();
    let mut n = 0u64;
    while let Some(d) = cursor.next().await {
        let d = d.map_err(query_err)?;
        let fields: Vec<(String, Val)> = d.iter().map(|(k, v)| (k.clone(), to_val(v))).collect();
        stats.add(&fields);
        n += 1;
    }
    let whole = if n < sampling.size as u64 {
        true
    } else {
        coll.count_documents(doc! {}).await.map_err(query_err)? == n
    };
    Ok((stats, n, whole))
}

async fn is_sharded(client: &Client, namespace: &str) -> bool {
    client
        .database("config")
        .collection::<Document>("collections")
        .find_one(doc! {"_id": namespace, "dropped": {"$ne": true}})
        .await
        .ok()
        .flatten()
        .is_some()
}

async fn topology(client: &Client) -> Result<String, AdapterError> {
    let hello = client
        .database("admin")
        .run_command(doc! {"hello": 1})
        .await
        .map_err(query_err)?;
    Ok(if hello.get_str("msg") == Ok("isdbgrid") {
        "sharded"
    } else if hello.contains_key("setName") {
        "replica_set"
    } else {
        "standalone"
    }
    .to_owned())
}

async fn run(
    intro: &MongodbIntrospector,
    filter: Option<Vec<String>>,
) -> Result<Introspection, AdapterError> {
    let client = &intro.client;
    let admin = client.database("admin");
    let build_info = admin
        .run_command(doc! {"buildInfo": 1})
        .await
        .map_err(query_err)?;
    let server = ServerInfo {
        version: build_info.get_str("version").unwrap_or_default().to_owned(),
        topology: topology(client).await?,
    };

    // Databases: the selected ones, else the one of the connection, else all.
    let wanted: Option<Vec<String>> = match (&filter, &intro.default_database) {
        (Some(f), _) => Some(f.clone()),
        (None, Some(db)) => Some(vec![db.clone()]),
        (None, None) => None,
    };
    let listed = client.list_database_names().await;
    let names: Vec<String> = match (&wanted, listed) {
        (Some(w), Ok(all)) => {
            if let Some(missing) = w.iter().find(|n| !all.contains(n)) {
                return Err(AdapterError::Query(format!(
                    "database `{missing}` does not exist or is not readable"
                )));
            }
            w.clone()
        }
        (Some(w), Err(_)) => w.clone(),
        (None, Ok(all)) => all
            .into_iter()
            .filter(|n| !SYSTEM_DATABASES.contains(&n.as_str()))
            .collect(),
        (None, Err(e)) => return Err(query_err(e)),
    };

    let mut databases = Vec::new();
    for name in &names {
        let db = client.database(name);
        let mut input = DatabaseInput {
            name: name.clone(),
            collections: Vec::new(),
            views: Vec::new(),
        };
        for info in list_collections(&db).await? {
            if info.name.starts_with("system.") {
                continue;
            }
            if info.kind == "view" {
                input.views.push(info.name);
                continue;
            }
            let mut options = info.options.clone();
            let validator = options.remove("validator").map(|v| json_of(&v));
            let validation_level = options.remove("validationLevel").and_then(into_string);
            let validation_action = options.remove("validationAction").and_then(into_string);
            let (stats, sampled, whole) = sample(&db, &info.name, intro.sampling).await?;
            let sharded = server.topology == "sharded"
                && is_sharded(client, &format!("{name}.{}", info.name)).await;
            input.collections.push(CollectionInput {
                kind: if info.kind == "timeseries" {
                    CollectionKind::Timeseries
                } else {
                    CollectionKind::Collection
                },
                options: json_object(&options),
                validator,
                validation_level,
                validation_action,
                indexes: list_indexes(&db, &info.name).await?,
                sample: Sample {
                    requested: intro.sampling.size,
                    mode: intro.sampling.mode,
                    sampled,
                    whole,
                    stats,
                },
                sharded,
                name: info.name,
            });
        }
        databases.push(input);
    }

    let references = probe_references(client, &databases).await?;
    let project_name = intro
        .default_database
        .clone()
        .unwrap_or_else(|| "mongodb".to_owned());
    Ok(build(
        &project_name,
        &server,
        &databases,
        &references,
        &mut SystemIdGen,
    ))
}

fn into_string(b: Bson) -> Option<String> {
    match b {
        Bson::String(s) => Some(s),
        _ => None,
    }
}

/// For every `ObjectId` field of every sampled collection: how many of its distinct values
/// are the `_id` of a document in each collection whose `_id` is an `ObjectId`.
async fn probe_references(
    client: &Client,
    databases: &[DatabaseInput],
) -> Result<References, AdapterError> {
    let targets: Vec<(String, &DatabaseInput, &CollectionInput)> = databases
        .iter()
        .flat_map(|db| {
            db.collections
                .iter()
                .filter(|c| {
                    c.sample
                        .stats
                        .field("_id")
                        .is_some_and(|f| f.values.types.contains_key("objectId"))
                })
                .map(move |c| (format!("{}.{}", db.name, c.name), db, c))
        })
        .collect();
    let mut out: References = BTreeMap::new();
    for db in databases {
        for c in &db.collections {
            let source = format!("{}.{}", db.name, c.name);
            for candidate in reference_candidates(&c.sample.stats) {
                let values: Vec<mongodb::bson::oid::ObjectId> = candidate
                    .values
                    .iter()
                    .map(|b| mongodb::bson::oid::ObjectId::from_bytes(*b))
                    .collect();
                let mut hits_for = Vec::new();
                for (qualified, tdb, tc) in &targets {
                    let coll = client.database(&tdb.name).collection::<Document>(&tc.name);
                    let mut hits = 0usize;
                    for chunk in values.chunks(PROBE_CHUNK) {
                        let ids: Vec<Bson> = chunk.iter().map(|id| Bson::ObjectId(*id)).collect();
                        hits += coll
                            .count_documents(doc! {"_id": {"$in": ids}})
                            .await
                            .map_err(query_err)? as usize;
                    }
                    hits_for.push(ReferenceHits {
                        target: qualified.clone(),
                        hits,
                        probed: values.len(),
                    });
                }
                out.insert((source.clone(), candidate.path.clone()), hits_for);
            }
        }
    }
    Ok(out)
}
