//! Acceptance tests for `remote:disk-usage`: `df -P -k` over SSH exec, its
//! last line parsed the way the handler does (JavaScript `parseInt`, so a
//! number followed by junk still counts).

mod remote_common;

use std::time::Duration;

use remote_common::*;
use winraid_lib::disk_usage::{remote_disk_usage, DiskUsage, DF_TIMEOUT};

const HEADER: &str = "Filesystem     1024-blocks      Used Available Capacity Mounted on\n";
const ROOT: &str = "/mnt/user/media";

fn df_reply(data_lines: &str) -> String {
    format!("{HEADER}{data_lines}")
}

fn nas_replying(stdout: &str) -> std::sync::Arc<FakeNas> {
    let nas = FakeNas::new();
    let stdout = stdout.to_string();
    nas.on_exec(move |_| ran(&stdout));
    nas
}

async fn error_of(stdout: &str) -> String {
    let nas = nas_replying(stdout);
    remote_disk_usage(&*nas, ROOT).await.expect_err("expected a failure").to_string()
}

#[test]
fn df_gets_a_minute() {
    assert_eq!(DF_TIMEOUT, Duration::from_secs(60));
}

#[tokio::test]
async fn reports_total_used_and_free_in_bytes() {
    let nas = nas_replying(&df_reply("/dev/md1  976762584 488381292 400000000  55% /mnt/user\n"));

    let usage = remote_disk_usage(&*nas, ROOT).await.unwrap();

    assert_eq!(
        usage,
        DiskUsage { total: 976_762_584 * 1024, used: 488_381_292 * 1024, free: 400_000_000 * 1024 }
    );
}

#[tokio::test]
async fn serialises_to_the_three_numbers_the_dashboard_reads() {
    let nas = nas_replying(&df_reply("/dev/md1 10 4 6 40% /mnt/user\n"));

    let value = serde_json::to_value(remote_disk_usage(&*nas, ROOT).await.unwrap()).unwrap();

    assert_eq!(value, serde_json::json!({ "total": 10 * 1024, "used": 4 * 1024, "free": 6 * 1024 }));
}

#[tokio::test]
async fn runs_exactly_one_quoted_df_over_ssh() {
    let nas = nas_replying(&df_reply("/dev/md1 10 4 6 40% /mnt/user\n"));

    remote_disk_usage(&*nas, ROOT).await.unwrap();

    assert_eq!(nas.commands(), [format!("df -P -k -- '{ROOT}'")]);
    assert_eq!(nas.calls().len(), 1, "nothing but the one exec: {:?}", nas.calls());
}

#[tokio::test]
async fn a_path_with_a_quote_in_it_cannot_break_out_of_the_command() {
    let nas = nas_replying(&df_reply("/dev/md1 10 4 6 40% /mnt\n"));

    remote_disk_usage(&*nas, "/mnt/it's $(rm -rf ~)").await.unwrap();

    assert_eq!(nas.commands(), ["df -P -k -- '/mnt/it'\\''s $(rm -rf ~)'"]);
    assert_eq!(outside_quotes(&nas.commands()[0]), "df -P -k -- ");
}

#[tokio::test]
async fn an_empty_folder_asks_about_the_root() {
    let nas = nas_replying(&df_reply("/dev/md1 10 4 6 40% /\n"));

    remote_disk_usage(&*nas, "").await.unwrap();

    assert_eq!(nas.commands(), ["df -P -k -- '/'"]);
}

#[tokio::test]
async fn a_path_that_cannot_be_quoted_is_refused_and_nothing_is_run() {
    let nas = nas_replying(&df_reply("/dev/md1 10 4 6 40% /\n"));

    let error = remote_disk_usage(&*nas, "/mnt/a\nb").await.unwrap_err();

    assert_eq!(error.to_string(), "control characters are not allowed in a shell argument");
    assert!(nas.calls().is_empty());
}

#[tokio::test]
async fn the_last_line_is_the_one_that_counts() {
    let nas = nas_replying(&df_reply("/dev/first 1 1 1 1% /a\n/dev/second 20 5 15 25% /b\n\n"));

    let usage = remote_disk_usage(&*nas, ROOT).await.unwrap();

    assert_eq!(usage, DiskUsage { total: 20 * 1024, used: 5 * 1024, free: 15 * 1024 });
}

#[tokio::test]
async fn columns_may_be_separated_by_tabs_and_runs_of_spaces() {
    let nas = nas_replying("  /dev/md1\t100   \t40\t60\t40%\t/mnt/user  \n");

    let usage = remote_disk_usage(&*nas, ROOT).await.unwrap();

    assert_eq!(usage, DiskUsage { total: 100 * 1024, used: 40 * 1024, free: 60 * 1024 });
}

#[tokio::test]
async fn a_number_followed_by_text_counts_like_parse_int() {
    let nas = nas_replying("/dev/md1 100x 50 50 50% /mnt\n");

    let usage = remote_disk_usage(&*nas, ROOT).await.unwrap();

    assert_eq!(usage.total, 100 * 1024);
}

#[tokio::test]
async fn no_output_is_an_empty_reply() {
    assert_eq!(error_of("").await, "Empty df output");
    assert_eq!(error_of("  \n \n\n").await, "Empty df output");
}

#[tokio::test]
async fn a_failing_df_is_judged_by_its_output_not_its_exit_status() {
    let nas = FakeNas::new();
    nas.on_exec(|_| exited(1, "df: /mnt/user/media: No such file or directory"));

    let error = remote_disk_usage(&*nas, ROOT).await.unwrap_err();

    assert_eq!(error.to_string(), "Empty df output");
}

#[tokio::test]
async fn too_few_columns_is_an_unexpected_format() {
    assert_eq!(error_of("/dev/md1 10 4 6\n").await, "Unexpected df output format");
    assert_eq!(error_of("only-one-word\n").await, "Unexpected df output format");
}

#[tokio::test]
async fn sizes_that_are_not_numbers_cannot_be_parsed() {
    assert_eq!(error_of("/dev/md1 abc 4 6 40% /mnt\n").await, "Could not parse df output");
    assert_eq!(error_of("/dev/md1 10 - 6 40% /mnt\n").await, "Could not parse df output");
    assert_eq!(error_of("/dev/md1 10 4 NaN 40% /mnt\n").await, "Could not parse df output");
}

#[tokio::test]
async fn a_header_with_no_data_line_cannot_be_parsed() {
    assert_eq!(error_of(HEADER).await, "Could not parse df output");
}

#[tokio::test]
async fn a_connection_without_ssh_exec_fails_with_the_sessions_message() {
    let nas = FakeNas::new();

    let error = remote_disk_usage(&*nas, ROOT).await.unwrap_err();

    assert_eq!(error.to_string(), "no SSH client");
}

#[tokio::test]
async fn a_server_that_refuses_the_exec_channel_fails_with_its_message() {
    let nas = FakeNas::new();
    nas.on_exec(|_| Err(exec_refused()));

    let error = remote_disk_usage(&*nas, ROOT).await.unwrap_err();

    assert_eq!(error.to_string(), "exec denied");
}

#[tokio::test]
async fn a_connection_lost_mid_command_fails_with_its_message() {
    let nas = FakeNas::new();
    nas.on_exec(|_| Err(channel_lost("The connection to the NAS was lost")));

    let error = remote_disk_usage(&*nas, ROOT).await.unwrap_err();

    assert_eq!(error.to_string(), "The connection to the NAS was lost");
}
