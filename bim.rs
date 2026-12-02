//! Interface de alto nível com o BIMCraft via TCP (porta de controle).
//!
//! Protocolo real (descoberto via engenharia reversa):
//!   → {"token":"<uuid>","op":"execute","command":"<cmd>","params":{...}}\n
//!   ← {"ok": <result>}\n   ou   {"error": "<msg>"}\n
//!
//! Outros ops: "hello", "catalog", "context", "script"
//! Token: lido de %APPDATA%\BIMCraft\bridge.json {"port":N,"token":"<uuid>"}

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;
use std::fs;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tracing::{debug, warn};

// ─── autenticação ─────────────────────────────────────────────────────────────

/// Lê o token de autenticação do bridge.json do BIMCraft.
/// Caminho: %APPDATA%\BIMCraft\bridge.json
pub fn read_bridge_token() -> anyhow::Result<String> {
    let appdata = std::env::var("APPDATA")
        .unwrap_or_else(|_| std::env::var("USERPROFILE").unwrap_or_default());
    let path = PathBuf::from(&appdata).join("BIMCraft").join("bridge.json");

    let raw = fs::read_to_string(&path)
        .map_err(|e| anyhow::anyhow!("bridge.json não encontrado em {}: {e}", path.display()))?;

    let v: Value = serde_json::from_str(&raw)
        .map_err(|e| anyhow::anyhow!("bridge.json inválido: {e}"))?;

    v["token"]
        .as_str()
        .map(|s| s.to_string())
        .ok_or_else(|| anyhow::anyhow!("bridge.json sem campo 'token'"))
}

// ─── sessão ───────────────────────────────────────────────────────────────────

/// Conexão viva com o BIMCraft. Reusável para múltiplas chamadas.
pub struct BimSession {
    token: String,
    writer: Mutex<tokio::net::tcp::OwnedWriteHalf>,
    reader: Mutex<BufReader<tokio::net::tcp::OwnedReadHalf>>,
}

impl BimSession {
    /// Conecta à porta de controle do BIMCraft e autentica com o token.
    pub async fn connect(addr: SocketAddr) -> anyhow::Result<Self> {
        let token = read_bridge_token()?;

        let stream = tokio::time::timeout(
            Duration::from_secs(5),
            TcpStream::connect(addr),
        )
        .await
        .map_err(|_| anyhow::anyhow!("timeout ao conectar no BIMCraft em {addr}"))??;

        stream.set_nodelay(true)?;
        let (read, write) = stream.into_split();
        let session = Self {
            token,
            writer: Mutex::new(write),
            reader: Mutex::new(BufReader::new(read)),
        };

        // Verifica conectividade
        let hello = session.raw_send(json!({"op": "hello"})).await?;
        let project = hello["project"].as_str().unwrap_or("?");
        debug!("BIMCraft conectado: projeto={project}");

        Ok(session)
    }

    /// Envia um objeto JSON (injeta o token automaticamente) e retorna a resposta.
    async fn raw_send(&self, mut req: Value) -> anyhow::Result<Value> {
        req["token"] = json!(self.token);
        let mut line = serde_json::to_string(&req)?;
        line.push('\n');

        {
            let mut w = self.writer.lock().await;
            w.write_all(line.as_bytes()).await?;
            w.flush().await?;
        }

        let mut buf = String::new();
        {
            let mut r = self.reader.lock().await;
            tokio::time::timeout(Duration::from_secs(30), r.read_line(&mut buf))
                .await
                .map_err(|_| anyhow::anyhow!("timeout aguardando resposta do BIMCraft"))??;
        }

        let resp: Value = serde_json::from_str(buf.trim())
            .map_err(|e| anyhow::anyhow!("JSON inválido do BIMCraft: {e} — raw: {buf}"))?;

        if let Some(err) = resp.get("error") {
            return Err(anyhow::anyhow!("{}", err.as_str().unwrap_or(&err.to_string())));
        }

        resp.get("ok")
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("resposta sem 'ok': {resp}"))
    }

    /// Executa um comando BIMCraft (op=execute) e retorna o campo `ok`.
    pub async fn execute(&self, command: &str, params: Value) -> anyhow::Result<Value> {
        debug!("→ execute:{command} {params}");
        let req = json!({
            "op": "execute",
            "command": command,
            "params": params
        });
        let res = self.raw_send(req).await
            .map_err(|e| anyhow::anyhow!("{command}: {e}"))?;
        debug!("← {}", serde_json::to_string(&res).unwrap_or_default().chars().take(200).collect::<String>());
        Ok(res)
    }

    /// Busca IDs de elementos em páginas.
    /// A resposta real usa `elements` (não `items`) e `count`.
    pub async fn fetch_ids(
        &self,
        category: &str,
        level: Option<&str>,
        max: usize,
    ) -> anyhow::Result<(Vec<u64>, u64)> {
        let page = 200usize;
        let mut all: Vec<u64> = Vec::new();
        let mut total = 0u64;
        let mut offset = 0usize;

        loop {
            let mut q = json!({ "category": category, "limit": page, "offset": offset });
            if let Some(lvl) = level.filter(|s| !s.is_empty()) {
                q["level"] = json!(lvl);
            }
            let res = self.execute("elements", q).await?;

            total = res["count"].as_u64().unwrap_or(0);
            // BIMCraft retorna "elements" (não "items")
            let items = res["elements"].as_array().map(Vec::as_slice).unwrap_or(&[]);

            let got = items.len();
            for item in items {
                if let Some(id) = item["id"].as_u64() {
                    all.push(id);
                }
            }

            if got < page || all.len() >= max || (total > 0 && all.len() as u64 >= total) {
                break;
            }
            offset += page;
        }

        warn_if_truncated(all.len(), total as usize, max, category);
        Ok((all, total))
    }

    /// Busca elementos completos (com geometria) de uma categoria.
    pub async fn fetch_elements(
        &self,
        category: &str,
        level: Option<&str>,
        max: usize,
    ) -> anyhow::Result<Vec<Value>> {
        let page = 100usize;
        let mut all: Vec<Value> = Vec::new();
        let mut total = 0u64;
        let mut offset = 0usize;

        loop {
            let mut q = json!({ "category": category, "limit": page, "offset": offset });
            if let Some(lvl) = level.filter(|s| !s.is_empty()) {
                q["level"] = json!(lvl);
            }
            let res = self.execute("elements", q).await?;

            total = res["count"].as_u64().unwrap_or(0);
            let items = res["elements"].as_array().cloned().unwrap_or_default();
            let got = items.len();
            all.extend(items);

            if got < page || all.len() >= max || (total > 0 && all.len() as u64 >= total) {
                break;
            }
            offset += page;
        }

        warn_if_truncated(all.len(), total as usize, max, category);
        Ok(all)
    }

    /// Retorna informações do projeto aberto.
    pub async fn hello(&self) -> anyhow::Result<Value> {
        self.raw_send(json!({"op": "hello"})).await
    }

    /// Retorna o contexto atual (view ativa, seleção).
    pub async fn context(&self) -> anyhow::Result<Value> {
        self.raw_send(json!({"op": "context"})).await
    }
}

fn warn_if_truncated(got: usize, total: usize, max: usize, cat: &str) {
    if total > 0 && got < total && got >= max {
        warn!("{cat}: {total} elementos, processados {got} (limite max={max})");
    }
}

/// Converte lista de IDs u64 para o formato `[id, ...]` esperado pelo `reinforce`.
pub fn ids_to_json(ids: &[u64]) -> Value {
    Value::Array(ids.iter().map(|&id| json!(id)).collect())
}
