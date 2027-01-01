use crate::graphql::JsonAssertions;
use std::sync::Arc;

use crate::db::Database;
use async_graphql::futures_util::StreamExt;
use async_graphql::{Request, Schema, UploadValue, Variables};
use axum::body::Bytes;
use serde_json::json;

use crate::backup::{Backup, BackupImporter, BackupManga, BackupSource, encode};
use crate::db;
use crate::download::ChapterLayout;
use crate::download::{DownloadConfig, DownloadQueue};
use crate::graphql::auth::{UserPermission, UserRole, UserType};
use crate::graphql::context::{GraphQLContext, attach_request_data};
use crate::graphql::http::TemporaryFileStorage;
use crate::source::SourceRegistry;
use crate::update::{UpdateConfig, Updater};

use super::{JobsMutation, JobsQuery, JobsSubscription};

type TestSchema = Schema<JobsQuery, JobsMutation, JobsSubscription>;

struct TestEnv {
    db: Arc<Database>,
    schema: TestSchema,
    importer: Arc<BackupImporter>,
    storage: Arc<TemporaryFileStorage>,
    _temp_dir: std::path::PathBuf,
}

async fn setup_env() -> TestEnv {
    let database = Arc::new(db::open(":memory:").await.unwrap());
    let sources = Arc::new(SourceRegistry::new());
    let temp_dir = std::env::temp_dir().join(format!("gqljobs-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let dl_config = DownloadConfig {
        max_sources_in_parallel: 1,
        download_as_cbz: false,
        downloads_root: temp_dir.join("downloads"),
        queue_file: temp_dir.join("queue.json"),
        layout: ChapterLayout {
            downloads: temp_dir.join("downloads").join("mangas"),
            cache: temp_dir.join("cache"),
            sources: Arc::clone(&sources),
        },
    };
    let downloads = Arc::new(DownloadQueue::new(
        database.as_ref().clone(),
        Arc::clone(&sources),
        dl_config,
    ));
    let updater = Arc::new(Updater::new(
        database.as_ref().clone(),
        Arc::clone(&sources),
        UpdateConfig::default(),
    ));
    let importer = Arc::new(BackupImporter::new());
    let storage = Arc::new(TemporaryFileStorage::new().unwrap());

    let schema = Schema::build(
        JobsQuery::default(),
        JobsMutation::default(),
        JobsSubscription::default(),
    )
    .data(downloads)
    .data(updater)
    .data(Arc::clone(&importer))
    .data(Arc::clone(&storage))
    .finish();

    TestEnv {
        db: database,
        schema,
        importer,
        storage,
        _temp_dir: temp_dir,
    }
}

fn admin_user() -> UserType {
    UserType::Admin {
        id: 1,
        roles: vec![UserRole::Admin],
    }
}

fn limited_user() -> UserType {
    UserType::User {
        id: 2,
        permissions: vec![],
        roles: vec![UserRole::User],
    }
}

async fn exec(env: &TestEnv, user: UserType, query: &str) -> serde_json::Value {
    let req = attach_request_data(
        Request::new(query),
        GraphQLContext::new(Arc::clone(&env.db), user),
    );
    let resp = env.schema.execute(req).await;
    serde_json::to_value(&resp).unwrap()
}

async fn seed_manga_and_chapters(db: &Database) {
    let conn = db::connect(db).await.unwrap();
    conn.execute(
        "INSERT INTO extension (apk_name, icon_url, name, pkg_name, version_name, version_code, lang, is_installed, has_update, is_obsolete, extension_lib) VALUES ('test.apk', '', 'TestExt', 'com.test', '1.0', 1, 'en', 1, 0, 0, '')",
        (),
    )
    .await
    .unwrap();
    conn.execute(
        "INSERT INTO source (id, name, lang, extension, content_warning) VALUES (100, 'TestSource', 'en', 1, 0)",
        (),
    )
    .await
    .unwrap();
    conn.execute(
        "INSERT INTO manga (id, url, title, initialized, source, status) VALUES (10, '/m/10', 'Test Manga', 1, 100, 1)",
        (),
    )
    .await
    .unwrap();
    conn.execute(
        "INSERT INTO chapter (id, url, name, date_upload, chapter_number, manga, source_order, is_downloaded) VALUES (101, '/c/101', 'Ch 1', 1000, 1.0, 10, 1, 1)",
        (),
    )
    .await
    .unwrap();
    conn.execute(
        "INSERT INTO chapter (id, url, name, date_upload, chapter_number, manga, source_order, is_downloaded) VALUES (102, '/c/102', 'Ch 2', 2000, 2.0, 10, 2, 0)",
        (),
    )
    .await
    .unwrap();
    conn.execute(
        "INSERT INTO chapteruser (chapter, user_id, is_downloaded, is_download_requested) VALUES (101, 1, 1, 1)",
        (),
    )
    .await
    .unwrap();
    conn.execute(
        "INSERT INTO chapteruser (chapter, user_id, is_downloaded, is_download_requested) VALUES (102, 1, 0, 0)",
        (),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn download_query_and_auth() {
    let env = setup_env().await;
    let res = exec(
        &env,
        admin_user(),
        "{ downloadStatus { state queue { position } } }",
    )
    .await;
    res.assert_no_errors();
    res.assert_at("/data/downloadStatus/state", "STOPPED");
    res.assert_at("/data/downloadStatus/queue", json!([]));

    let unauth = exec(&env, UserType::Visitor, "{ downloadStatus { state } }").await;
    drop(env);
    unauth.assert_at("/errors/0/message", "Unauthorized");
}

#[tokio::test]
async fn download_mutations_full_lifecycle() {
    let env = setup_env().await;
    seed_manga_and_chapters(&env.db).await;

    let forbidden = exec(
        &env,
        limited_user(),
        r"mutation { enqueueChapterDownload(input: { id: 102 }) { downloadStatus { state } } }",
    )
    .await;
    forbidden.assert_at("/errors/0/message", "Forbidden");

    let enq1 = exec(
        &env,
        admin_user(),
        r#"mutation { enqueueChapterDownload(input: { clientMutationId: "m1", id: 102 }) { clientMutationId downloadStatus { state queue { position } } } }"#,
    )
    .await;
    enq1.assert_no_errors();
    enq1.assert_at("/data/enqueueChapterDownload/clientMutationId", "m1");
    assert_eq!(
        enq1.at("/data/enqueueChapterDownload/downloadStatus/queue")
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let deq1 = exec(
        &env,
        admin_user(),
        r#"mutation { dequeueChapterDownload(input: { clientMutationId: "m2", id: 102 }) { clientMutationId downloadStatus { queue { position } } } }"#,
    )
    .await;
    deq1.assert_no_errors();
    deq1.assert_at("/data/dequeueChapterDownload/clientMutationId", "m2");
    deq1.assert_at(
        "/data/dequeueChapterDownload/downloadStatus/queue",
        json!([]),
    );

    let enq_many = exec(
        &env,
        admin_user(),
        r#"mutation { enqueueChapterDownloads(input: { clientMutationId: "m3", ids: [102] }) { clientMutationId downloadStatus { queue { position } } } }"#,
    )
    .await;
    enq_many.assert_no_errors();
    assert_eq!(
        enq_many
            .at("/data/enqueueChapterDownloads/downloadStatus/queue")
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let reorder1 = exec(
        &env,
        admin_user(),
        r#"mutation { reorderChapterDownload(input: { clientMutationId: "r1", chapterId: 102, to: 0 }) { clientMutationId downloadStatus { queue { position } } } }"#,
    )
    .await;
    reorder1.assert_no_errors();

    let reorder_missing = exec(
        &env,
        admin_user(),
        r"mutation { reorderChapterDownload(input: { chapterId: 999, to: 0 }) { downloadStatus { state } } }",
    )
    .await;
    reorder_missing.assert_no_errors();

    let reorder_negative = exec(
        &env,
        admin_user(),
        r"mutation { reorderChapterDownload(input: { chapterId: 102, to: -1 }) { downloadStatus { state } } }",
    )
    .await;
    reorder_negative.assert_at("/errors/0/message", "'to' must be over or equal to 0");

    let reorder_many = exec(
        &env,
        admin_user(),
        r#"mutation { reorderChapterDownloads(input: { clientMutationId: "r2", reorders: [{ chapterId: 102, to: 0 }] }) { clientMutationId downloadStatus { queue { position } } } }"#,
    )
    .await;
    reorder_many.assert_no_errors();

    let deq_many = exec(
        &env,
        admin_user(),
        r#"mutation { dequeueChapterDownloads(input: { clientMutationId: "m4", ids: [102] }) { clientMutationId downloadStatus { queue { position } } } }"#,
    )
    .await;
    drop(env);
    deq_many.assert_no_errors();
}

#[tokio::test]
async fn download_control_mutations() {
    let env = setup_env().await;
    seed_manga_and_chapters(&env.db).await;

    let start = exec(
        &env,
        admin_user(),
        r#"mutation { startDownloader(input: { clientMutationId: "s1" }) { clientMutationId downloadStatus { state } } }"#,
    )
    .await;
    start.assert_no_errors();

    let stop = exec(
        &env,
        admin_user(),
        r#"mutation { stopDownloader(input: { clientMutationId: "s2" }) { clientMutationId downloadStatus { state } } }"#,
    )
    .await;
    stop.assert_no_errors();
    stop.assert_at("/data/stopDownloader/downloadStatus/state", "STOPPED");

    let clear = exec(
        &env,
        admin_user(),
        r#"mutation { clearDownloader(input: { clientMutationId: "s3" }) { clientMutationId downloadStatus { state queue { position } } } }"#,
    )
    .await;
    clear.assert_no_errors();
    clear.assert_at("/data/clearDownloader/downloadStatus/queue", json!([]));

    let del_one = exec(
        &env,
        admin_user(),
        r#"mutation { deleteDownloadedChapter(input: { clientMutationId: "d1", id: 101 }) { clientMutationId chapters { id isDownloaded } } }"#,
    )
    .await;
    del_one.assert_no_errors();
    del_one.assert_at("/data/deleteDownloadedChapter/chapters/id", 101);
    del_one.assert_at("/data/deleteDownloadedChapter/chapters/isDownloaded", false);

    let del_missing = exec(
        &env,
        admin_user(),
        r"mutation { deleteDownloadedChapter(input: { id: 9999 }) { chapters { id } } }",
    )
    .await;
    assert!(
        del_missing
            .get("errors")
            .unwrap_or(&serde_json::Value::Null)
            .is_array()
    );

    let del_bulk = exec(
        &env,
        admin_user(),
        r#"mutation { deleteDownloadedChapters(input: { clientMutationId: "d2", ids: [101, 102] }) { clientMutationId chapters { id } } }"#,
    )
    .await;
    drop(env);
    del_bulk.assert_no_errors();
    assert_eq!(
        del_bulk
            .at("/data/deleteDownloadedChapters/chapters")
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn download_subscriptions_emit_initial_and_updates() {
    let env = setup_env().await;

    let req1 = attach_request_data(
        Request::new("subscription { downloadChanged { state } }"),
        GraphQLContext::new(Arc::clone(&env.db), admin_user()),
    );
    let mut stream1 = env.schema.execute_stream(req1);
    let first1 = stream1.next().await.unwrap();
    let v1 = serde_json::to_value(&first1).unwrap();
    v1.assert_at("/data/downloadChanged/state", "STOPPED");

    let req2 = attach_request_data(
        Request::new(
            "subscription { downloadStatusChanged(input: { maxUpdates: 10 }) { state initial { position } omittedUpdates } }",
        ),
        GraphQLContext::new(Arc::clone(&env.db), admin_user()),
    );
    let mut stream2 = env.schema.execute_stream(req2);
    let first2 = stream2.next().await.unwrap();
    drop(stream2);
    drop(stream1);
    drop(env);
    let v2 = serde_json::to_value(&first2).unwrap();
    v2.assert_at("/data/downloadStatusChanged/state", "STOPPED");
    v2.assert_at("/data/downloadStatusChanged/initial", json!([]));
    v2.assert_at("/data/downloadStatusChanged/omittedUpdates", false);
}

#[tokio::test]
async fn update_queries_mutations_and_subscriptions() {
    let env = setup_env().await;

    let status = exec(&env, admin_user(), "{ updateStatus { isRunning } }").await;
    status.assert_no_errors();
    status.assert_at("/data/updateStatus/isRunning", false);

    let lib_status = exec(
        &env,
        admin_user(),
        "{ libraryUpdateStatus { jobsInfo { isRunning totalJobs } } }",
    )
    .await;
    lib_status.assert_no_errors();
    lib_status.assert_at("/data/libraryUpdateStatus/jobsInfo/totalJobs", 0);

    let ts = exec(&env, admin_user(), "{ lastUpdateTimestamp { timestamp } }").await;
    ts.assert_no_errors();
    ts.assert_at("/data/lastUpdateTimestamp/timestamp", "0");

    let unauth = exec(
        &env,
        UserType::Visitor,
        "{ lastUpdateTimestamp { timestamp } }",
    )
    .await;
    unauth.assert_at("/errors/0/message", "Unauthorized");

    let upd_lib = exec(
        &env,
        admin_user(),
        r#"mutation { updateLibrary(input: { clientMutationId: "u1", categories: null }) { clientMutationId updateStatus { jobsInfo { isRunning } } } }"#,
    )
    .await;
    upd_lib.assert_no_errors();
    upd_lib.assert_at("/data/updateLibrary/clientMutationId", "u1");

    let upd_manga = exec(
        &env,
        admin_user(),
        r#"mutation { updateLibraryManga(input: { clientMutationId: "u2" }) { clientMutationId updateStatus { isRunning } } }"#,
    )
    .await;
    upd_manga.assert_no_errors();

    let upd_cat = exec(
        &env,
        admin_user(),
        r#"mutation { updateCategoryManga(input: { clientMutationId: "u3", categories: [0] }) { clientMutationId updateStatus { isRunning } } }"#,
    )
    .await;
    upd_cat.assert_no_errors();

    let stop = exec(
        &env,
        admin_user(),
        r#"mutation { updateStop(input: { clientMutationId: "u4" }) { clientMutationId } }"#,
    )
    .await;
    stop.assert_no_errors();
    stop.assert_at("/data/updateStop/clientMutationId", "u4");

    let req1 = attach_request_data(
        Request::new("subscription { updateStatusChanged { isRunning } }"),
        GraphQLContext::new(Arc::clone(&env.db), admin_user()),
    );
    let mut stream1 = env.schema.execute_stream(req1);
    let first1 = serde_json::to_value(stream1.next().await.unwrap()).unwrap();
    first1.assert_at("/data/updateStatusChanged/isRunning", false);

    let req2 = attach_request_data(
        Request::new(
            "subscription { libraryUpdateStatusChanged(input: { maxUpdates: 5 }) { jobsInfo { isRunning } omittedUpdates } }",
        ),
        GraphQLContext::new(Arc::clone(&env.db), admin_user()),
    );
    let mut stream2 = env.schema.execute_stream(req2);
    let first2 = serde_json::to_value(stream2.next().await.unwrap()).unwrap();
    drop(stream2);
    drop(stream1);
    drop(env);
    first2.assert_at("/data/libraryUpdateStatusChanged/jobsInfo/isRunning", false);
    first2.assert_at("/data/libraryUpdateStatusChanged/omittedUpdates", false);
}

fn make_upload_request(query: &str, bytes: &[u8]) -> Request {
    let mut req = Request::new(query).variables(Variables::from_json(json!({ "file": null })));
    req.set_upload(
        "variables.file",
        UploadValue {
            filename: "backup.tachibk".to_owned(),
            content_type: Some("application/octet-stream".to_owned()),
            content: Bytes::copy_from_slice(bytes),
        },
    );
    req
}

async fn execute_upload(env: &TestEnv, request: Request) -> serde_json::Value {
    let request = attach_request_data(
        request,
        GraphQLContext::new(Arc::clone(&env.db), admin_user()),
    );
    serde_json::to_value(env.schema.execute(request).await).unwrap()
}

async fn poll_restore_until_done(env: &TestEnv, restore_id: &str) -> String {
    for _ in 0..250 {
        let status_res = exec(
            env,
            admin_user(),
            &format!(
                r#"{{ restoreStatus(id: "{restore_id}") {{ state totalManga mangaProgress }} }}"#
            ),
        )
        .await;
        status_res.assert_no_errors();
        let state = status_res
            .at("/data/restoreStatus/state")
            .as_str()
            .unwrap()
            .to_owned();
        if state == "SUCCESS" || state == "FAILURE" {
            return state;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    String::new()
}

#[tokio::test]
async fn backup_queries_and_mutations() {
    let env = setup_env().await;

    let create_res = exec(
        &env,
        admin_user(),
        r#"mutation { createBackup(input: { clientMutationId: "b1", flags: { includeCategories: true } }) { clientMutationId url } }"#,
    )
    .await;
    create_res.assert_no_errors();
    create_res.assert_at("/data/createBackup/clientMutationId", "b1");
    let url = create_res.at("/data/createBackup/url").as_str().unwrap();
    assert!(url.starts_with("/api/graphql/files/backup/"));
    let token = url.strip_prefix("/api/graphql/files/backup/").unwrap();
    assert!(env.storage.retrieve_file(token).is_some());

    let create_no_settings = exec(
        &env,
        UserType::User {
            id: 1,
            permissions: vec![UserPermission::DownloadChapters],
            roles: vec![UserRole::User],
        },
        r"mutation { createBackup(input: { includeServerSettings: true }) { url } }",
    )
    .await;
    drop(env);
    create_no_settings.assert_no_errors();
}

#[tokio::test]
async fn backup_validation_and_restore() {
    let env = setup_env().await;

    let backup = Backup {
        backup_sources: vec![BackupSource {
            name: Some("MissingSrc".to_owned()),
            source_id: Some(777),
            meta: vec![],
        }],
        ..Default::default()
    };
    let backup_bytes = encode(&backup).unwrap();

    let rejected = env
        .schema
        .execute(attach_request_data(
            make_upload_request(
                "query($file: Upload!) { validateBackup(input: { backup: $file }) { missingSources { id } } }",
                &backup_bytes,
            ),
            GraphQLContext::new(Arc::clone(&env.db), admin_user()),
        ))
        .await;
    assert_eq!(
        rejected.errors.first().unwrap().message,
        "The Upload type is only allowed to be defined on a mutation"
    );

    let val_req = crate::graphql::http::promote_upload_query(make_upload_request(
        "query VALIDATE_BACKUP($file: Upload!) { validateBackup(input: { backup: $file }) { missingSources { id name } missingTrackers { name } } }",
        &backup_bytes,
    ));
    assert!(val_req.query.starts_with("mutation VALIDATE_BACKUP"));
    let val_resp = execute_upload(&env, val_req).await;
    val_resp.assert_no_errors();
    assert!(
        val_resp
            .at("/data/validateBackup/missingSources")
            .is_array()
    );
    assert!(
        val_resp
            .at("/data/validateBackup/missingTrackers")
            .is_array()
    );

    let bad_val_req = crate::graphql::http::promote_upload_query(make_upload_request(
        "query($file: Upload!) { validateBackup(input: { backup: $file }) { missingSources { id } } }",
        b"not-a-gzip-backup",
    ));
    let bad_val_resp = execute_upload(&env, bad_val_req).await;
    assert!(
        bad_val_resp
            .get("errors")
            .unwrap_or(&serde_json::Value::Null)
            .is_array()
    );

    let restore_req = make_upload_request(
        r#"mutation($file: Upload!) { restoreBackup(input: { clientMutationId: "rb1", backup: $file }) { clientMutationId id status { state totalManga mangaProgress } } }"#,
        &backup_bytes,
    );
    let restore_resp = execute_upload(&env, restore_req).await;
    restore_resp.assert_no_errors();
    restore_resp.assert_at("/data/restoreBackup/clientMutationId", "rb1");
    let initial_state = restore_resp
        .at("/data/restoreBackup/status/state")
        .as_str()
        .unwrap();
    assert_ne!(initial_state, "IDLE");
    assert_ne!(initial_state, "FAILURE");
    let restore_id = restore_resp.at("/data/restoreBackup/id").as_str().unwrap();

    assert_eq!(poll_restore_until_done(&env, restore_id).await, "SUCCESS");

    let missing_status = exec(
        &env,
        admin_user(),
        r#"{ restoreStatus(id: "nonexistent") { state } }"#,
    )
    .await;
    missing_status.assert_no_errors();
    missing_status.assert_at("/data/restoreStatus", serde_json::Value::Null);

    assert!(env.importer.get_restore_state("nonexistent").is_none());
    drop(env);
}

#[tokio::test]
async fn restore_backup_runs_async_and_reaches_success() {
    let env = setup_env().await;

    let backup_manga = (0..40)
        .map(|i| BackupManga {
            source: Some(100),
            url: Some(format!("/m/async-{i}")),
            title: Some(format!("Async Manga {i}")),
            favorite: Some(true),
            ..Default::default()
        })
        .collect();
    let backup = Backup {
        backup_manga,
        backup_sources: vec![BackupSource {
            name: Some("TestSrc".to_owned()),
            source_id: Some(100),
            meta: vec![],
        }],
        ..Default::default()
    };
    let backup_bytes = encode(&backup).unwrap();

    let restore_req = make_upload_request(
        r#"mutation($file: Upload!) { restoreBackup(input: { clientMutationId: "async1", backup: $file }) { clientMutationId id status { state totalManga mangaProgress } } }"#,
        &backup_bytes,
    );
    let restore_resp = execute_upload(&env, restore_req).await;
    restore_resp.assert_no_errors();
    restore_resp.assert_at("/data/restoreBackup/clientMutationId", "async1");
    assert!(restore_resp.at("/data/restoreBackup/status").is_object());
    let initial_state = restore_resp
        .at("/data/restoreBackup/status/state")
        .as_str()
        .unwrap();
    assert_ne!(initial_state, "IDLE");
    assert_ne!(initial_state, "FAILURE");
    let restore_id = restore_resp.at("/data/restoreBackup/id").as_str().unwrap();

    assert_eq!(poll_restore_until_done(&env, restore_id).await, "SUCCESS");

    let bad_req = make_upload_request(
        "mutation($file: Upload!) { restoreBackup(input: { backup: $file }) { id status { state } } }",
        b"not-a-valid-backup",
    );
    let bad_resp = serde_json::to_value(
        env.schema
            .execute(attach_request_data(
                bad_req,
                GraphQLContext::new(Arc::clone(&env.db), admin_user()),
            ))
            .await,
    )
    .unwrap();
    drop(env);
    bad_resp.assert_no_errors();
    bad_resp.assert_at("/data/restoreBackup/status/state", "FAILURE");
}
