//! Worked host database example.

mod common;

use std::collections::HashMap;
use std::sync::Arc;

use tempfile::tempdir;

use grunt::{Dependency, DependencySource, Grunt, HostApi, HostRegistry};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct User {
    id: u64,
    name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
enum DbError {
    NotFound,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct UpdateUserRequest {
    user_id: u64,
    new_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct UpdateUserResponse {
    updated_user: User,
}

#[derive(Debug, Default)]
struct DbInner {
    users: HashMap<u64, User>,
    fetch_calls: u32,
    save_calls: u32,
}

type DbState = Arc<tokio::sync::Mutex<DbInner>>;

#[derive(Debug, Default)]
struct DbHostApi;

impl HostApi<DbState> for DbHostApi {
    fn register(
        &self,
        registry: &mut HostRegistry<DbState>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        registry.register_script_entrypoint(
            Some("UpdateUserRequest"),
            "UpdateUserResponse",
            "DbError",
        );
        grunt::register_host_fn!(
            registry,
            "fetch_user",
            |state: &mut DbState, id: u64| async move {
                let mut db = state.lock().await;
                db.fetch_calls += 1;
                db.users.get(&id).cloned().ok_or(DbError::NotFound)
            }
        );

        grunt::register_host_fn!(
            registry,
            "save_user",
            |state: &mut DbState, user: User| async move {
                let mut db = state.lock().await;
                db.save_calls += 1;
                db.users.insert(user.id, user);
                Ok::<(), DbError>(())
            }
        );

        Ok(())
    }
}

#[tokio::test]
async fn worked_db_example_updates_user() {
    let root = tempdir().expect("tempdir");
    let mut config = common::test_config_with_host(root.path().to_path_buf(), Box::new(DbHostApi));
    config.template.dependencies.push(Dependency {
        name: "serde".to_owned(),
        version: "1".to_owned(),
        source: DependencySource::CratesIo,
        features: vec!["derive".to_owned()],
    });

    let grunt = Grunt::new(config).await.expect("new grunt");

    let source = common::script(
        r#"
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct User {
    id: u64,
    name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum DbError {
    NotFound,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct UpdateUserRequest {
    user_id: u64,
    new_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct UpdateUserResponse {
    updated_user: User,
}

grunt_guest::declare_host_fns! {
    fn fetch_user(id: u64) -> Result<User, DbError>;
    fn save_user(user: User) -> Result<(), DbError>;
}

#[grunt_guest::main]
fn execute(req: UpdateUserRequest) -> Result<UpdateUserResponse, DbError> {
    let mut user = fetch_user(req.user_id)?;
    user.name = req.new_name;
    save_user(user.clone())?;
    Ok(UpdateUserResponse { updated_user: user })
}
"#,
    );

    let compiled = grunt.prepare(source).await.expect("prepare");
    let prepared = compiled.bind::<UpdateUserRequest, UpdateUserResponse>();

    let db_state: DbState = Arc::new(tokio::sync::Mutex::new(DbInner::default()));
    {
        let mut db = db_state.lock().await;
        db.users.insert(
            1,
            User {
                id: 1,
                name: "Alice".to_owned(),
            },
        );
    }

    let response = prepared
        .execute(
            UpdateUserRequest {
                user_id: 1,
                new_name: "Alice Smith".to_owned(),
            },
            db_state.clone(),
        )
        .await
        .expect("execute");

    assert_eq!(response.updated_user.name, "Alice Smith");
    let db = db_state.lock().await;
    assert_eq!(db.fetch_calls, 1);
    assert_eq!(db.save_calls, 1);
    assert_eq!(db.users.get(&1).expect("user").name, "Alice Smith");
}
