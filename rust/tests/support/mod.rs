use anyhow::{Context, Result, ensure};
use lapin::{
    Channel, Connection, ConnectionProperties, options::QueueDeclareOptions, types::FieldTable,
};
use reqwest::Url;
use sqlx::PgPool;
use std::{
    env,
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const ROUTE: &str = "board.production-planning.resources";
pub const SECRET: &str = "test-secret-for-ephemeral-board-db-only";

fn url(name: &str) -> Result<Url> {
    let url = Url::parse(
        &env::var(name).with_context(|| format!("Set {name} to an isolated test instance"))?,
    )?;
    ensure!(
        matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")),
        "Test instances must be local"
    );
    let name = url.path().trim_start_matches('/');
    ensure!(
        (name == "board_rust_test" || name.starts_with("board_rust_test_"))
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
        "Expected an isolated test database or vhost"
    );
    Ok(url)
}

pub struct Server {
    child: Child,
    pub address: String,
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct TestDb {
    admin: PgPool,
    name: String,
    pub url: Url,
    pub db: PgPool,
    pub rabbit: Url,
    _broker: Connection,
    pub channel: Channel,
}

impl TestDb {
    pub async fn listener(&self, route: &str) -> Result<lapin::Queue> {
        use lapin::{ExchangeKind, options::*};
        self.channel
            .exchange_declare(
                "erp".into(),
                ExchangeKind::Topic,
                ExchangeDeclareOptions {
                    durable: true,
                    ..Default::default()
                },
                FieldTable::default(),
            )
            .await?;
        let q = self
            .channel
            .queue_declare(
                "".into(),
                QueueDeclareOptions {
                    exclusive: true,
                    ..Default::default()
                },
                FieldTable::default(),
            )
            .await?;
        self.channel
            .queue_bind(
                q.name().clone(),
                "erp".into(),
                route.into(),
                QueueBindOptions::default(),
                FieldTable::default(),
            )
            .await?;
        Ok(q)
    }
    pub async fn new() -> Result<Self> {
        let mut database = url("BOARD_RUST_TEST_DATABASE_URL")?;
        let rabbit = url("BOARD_RUST_TEST_RABBITMQ_URL")?;
        let broker = Connection::connect(rabbit.as_str(), ConnectionProperties::default()).await?;
        let channel = broker.create_channel().await?;
        let queue = channel
            .queue_declare(
                ROUTE.into(),
                QueueDeclareOptions::durable(),
                FieldTable::default(),
            )
            .await?;
        ensure!(
            queue.consumer_count() == 0 && queue.message_count() == 0,
            "Use an empty test vhost"
        );
        let admin = PgPool::connect(database.as_str()).await?;
        let name = format!(
            "board_rust_test_{}",
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        );
        sqlx::query(&format!("CREATE DATABASE {name}"))
            .execute(&admin)
            .await?;
        database.set_path(&name);
        let db = PgPool::connect(database.as_str()).await?;
        Ok(Self {
            admin,
            name,
            url: database,
            db,
            rabbit,
            _broker: broker,
            channel,
        })
    }

    pub async fn finish(self) -> Result<()> {
        self.db.close().await;
        // PostgreSQL can still be releasing connections from the stopped test server.
        sqlx::query(&format!("DROP DATABASE {} WITH (FORCE)", self.name))
            .execute(&self.admin)
            .await?;
        self.admin.close().await;
        Ok(())
    }

    pub fn migrate(&self, action: &str) -> Result<String> {
        let out = Command::new(env!("CARGO_BIN_EXE_board-server"))
            .args(["migrate", action])
            .env("DATABASE_URL", self.url.as_str())
            .output()?;
        ensure!(
            out.status.success(),
            "migration failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8(out.stdout)?)
    }

    pub fn start(
        &self,
        database: &Url,
        central: Option<&str>,
        erp: Option<&str>,
    ) -> Result<Server> {
        let endpoint = Url::parse(
            &env::var("BOARD_RUST_TEST_MINIO_URL")
                .context("Set BOARD_RUST_TEST_MINIO_URL to the isolated test storage")?,
        )?;
        ensure!(
            endpoint.host_str() == Some("127.0.0.1")
                && endpoint.scheme() == "http"
                && endpoint.port().is_some(),
            "Test storage must be local"
        );
        let mut child = Command::new(env!("CARGO_BIN_EXE_board-server"))
            .env("DATABASE_URL", database.as_str())
            .env("RABBITMQ_URL", self.rabbit.as_str())
            .env("REDIS_URL", "")
            .env("MINIO_DISABLED", "false")
            .env("MINIO_ENDPOINT", "127.0.0.1")
            .env("MINIO_PORT", endpoint.port().unwrap().to_string())
            .env("MINIO_USE_SSL", "false")
            .env("MINIO_PATH_STYLE", "true")
            .env("MINIO_PUBLIC_BASE_URL", endpoint.as_str())
            .env("MINIO_LOCAL_BASE_URL", endpoint.as_str())
            .env("MINIO_ROOT_USER", "boardqa")
            .env("MINIO_ROOT_PASSWORD", "local-board-qa-store")
            .env("MINIO_BUCKET_NAME", "board-rust-qa")
            .env("PORT", "0")
            .env("HOST", "127.0.0.1")
            .env("PRIVATE_KEY", SECRET)
            .env(
                "COMMENTS_COUNTERS_KEY",
                "private-local-test-key-for-comment-counters",
            )
            .env("APPLICATION_TYPE", "qa")
            .env(
                "ALLOWED_ORIGIN",
                "https://board.test,http://isolated.invalid",
            )
            .env("ERP_CLIENT_OFFLINE_HOST", "https://board.test")
            .env("AUTH_SERVICE_URL", central.unwrap_or(""))
            .env("ERP_API_URL", erp.unwrap_or(""))
            .stderr(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        let stderr = child.stderr.take().context("server stderr")?;
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr)
                .lines()
                .map_while(std::result::Result::ok)
            {
                if let Some(address) = line.strip_prefix("HTTP listening on ") {
                    let _ = sender.send(format!("http://{address}"));
                } else {
                    eprintln!("{line}");
                }
            }
        });
        let mut server = Server {
            child,
            address: String::new(),
        };
        server.address = receiver.recv_timeout(Duration::from_secs(30))?;
        Ok(server)
    }
}
