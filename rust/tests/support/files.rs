use anyhow::{Context, Result};
use reqwest::{Client, Method};
use serde_json::{Value, json};
use std::time::Duration;

pub async fn check(http: &Client, base: &str, token: &str) -> Result<()> {
    let request = |m, p: &str| {
        http.request(m, format!("{base}{p}"))
            .header("origin", "https://board.test")
            .bearer_auth(token)
    };
    let file = json!({"fileName":"release.txt","mimeType":"text/plain","size":5});
    let create = |path: &str| request(Method::POST, path).json(&file).send();
    let content = create("/api/s3/presign")
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    let put = |url: &Value| http.put(url.as_str().unwrap()).body("hello").send();
    put(&content["presignedUrl"]).await?.error_for_status()?;
    assert_eq!(
        http.get(content["publicUrl"].as_str().unwrap())
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?,
        "hello"
    );
    let signed = create("/api/tasks/50/attachments/presign")
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    let mut data = file.clone();
    data["objectName"] = signed["objectName"].clone();
    let confirm = |id: i32| {
        request(
            Method::POST,
            &format!("/api/tasks/{id}/attachments/confirm"),
        )
        .json(&data)
        .send()
    };
    assert_eq!(confirm(50).await?.status(), 400);
    put(&signed["presignedUrl"]).await?.error_for_status()?;
    assert_eq!(confirm(51).await?.status(), 400);
    let a = confirm(50)
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(
        confirm(50)
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?["id"],
        a["id"]
    );
    request(
        Method::DELETE,
        &format!("/api/tasks/50/attachments/{}", a["id"]),
    )
    .send()
    .await?
    .error_for_status()?;
    let mut url = reqwest::Url::parse(signed["presignedUrl"].as_str().context("signed URL")?)?;
    url.set_query(None);
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if http.get(url.clone()).send().await?.status() == 404 {
                return Ok::<(), reqwest::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await??;
    let raw=request(Method::POST,"/api/s3/upload").header("Content-Type","multipart/form-data; boundary=qa").body("--qa\r\nContent-Disposition: form-data; name=\"document\"; filename=\"sample.txt\"\r\nContent-Type: text/plain\r\n\r\nhello\r\n--qa--\r\n").send().await?.error_for_status()?.json::<Value>().await?;
    let host = std::env::var("BOARD_RUST_TEST_MINIO_URL")?;
    let result = http
        .get(format!(
            "{host}/board-rust-qa/{}",
            raw["id"].as_str().unwrap()
        ))
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        result.headers()["x-amz-meta-hash"],
        "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
    );
    assert_eq!(result.text().await?, "hello");
    Ok(())
}
