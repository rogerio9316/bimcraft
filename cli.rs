//! CLI principal — integra BIMCraft via TCP e orquestra a armação.
//!
//! Modos de operação:
//!   1. `ma-rebars arm beams   --host 127.0.0.1:3000`  — arma vigas
//!   2. `ma-rebars arm columns --host ...`              — arma pilares
//!   3. `ma-rebars arm floors  --host ...`              — arma lajes
//!   4. `ma-rebars arm footings --host ...`             — arma sapatas
//!   5. `ma-rebars arm all     --host ...`              — tudo em sequência
//!   6. `ma-rebars check       --host ...`              — verifica NBR 6118
//!   7. `ma-rebars export xlsx --host ... --out arq.xlsx`
//!   8. `ma-rebars inspect     --host ...`              — resumo estrutural
//!
//! O WASM plugin pode chamar este executável via `std::process::Command` como
//! sidecar, passando `--host` e `--json` para saída JSON parsável.

use anyhow::Result;
use clap::{Parser, Subcommand};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::path::PathBuf;
use tracing::info;

use crate::bim::BimSession;
use crate::geometry::{
    beam_reinforce_params, column_reinforce_params, floor_reinforce_params,
    footing_reinforce_params,
};
use crate::nbr::extract_and_group;
use crate::export::export_project_xlsx;

#[derive(Parser, Debug)]
#[command(name = "ma-rebars", version = "1.0.0",
          about = "MA-Rebars 2026 — armação estrutural para BIMCraft (nativo Rust)")]
pub struct Cli {
    /// Endereço do servidor de controle BIMCraft (settings.json > agents.port)
    #[arg(long, default_value = "127.0.0.1:3000", global = true)]
    host: SocketAddr,

    /// Nível BIM a filtrar (ex: "Level 1"). Vazio = todos os níveis.
    #[arg(long, default_value = "", global = true)]
    level: String,

    /// fck do concreto em MPa
    #[arg(long, default_value_t = 25.0, global = true)]
    fck: f64,

    /// Classe de agressividade ambiental (1–4, NBR 6118 Tabela 7.2)
    #[arg(long, default_value_t = 2, global = true)]
    caa: i64,

    /// Saída em JSON puro (para integração com WASM sidecar ou scripts)
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Arma elementos estruturais
    Arm {
        #[command(subcommand)]
        what: ArmTarget,
    },
    /// Verifica conformidade NBR 6118
    Check {
        /// Categoria (beam|column|floor|footing|all)
        #[arg(default_value = "all")]
        category: String,
    },
    /// Exporta quadro de armação
    Export {
        /// Formato de saída
        #[arg(default_value = "xlsx")]
        format: String,
        /// Arquivo de saída
        #[arg(long, default_value = "quadro_armacao.xlsx")]
        out: PathBuf,
    },
    /// Resumo estrutural do projeto
    Inspect,
}

#[derive(Subcommand, Debug)]
enum ArmTarget {
    Beams   { #[arg(long, default_value_t = 30.0)] cover: f64 },
    Columns { #[arg(long, default_value_t = 30.0)] cover: f64 },
    Floors  { #[arg(long, default_value_t = 25.0)] cover: f64 },
    Footings { #[arg(long, default_value_t = 50.0)] cover: f64 },
    All     { },
}

pub fn run() -> Result<()> {
    let cli = Cli::parse();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async_run(cli))
}

async fn async_run(cli: Cli) -> Result<()> {
    let sess = BimSession::connect(cli.host).await?;
    let level = if cli.level.is_empty() { None } else { Some(cli.level.as_str()) };

    let out = match cli.cmd {
        Cmd::Arm { what } => arm(&sess, what, level, cli.fck, cli.caa).await?,
        Cmd::Check { category } => check(&sess, &category, level, cli.fck, cli.caa).await?,
        Cmd::Export { format, out } => export_cmd(&sess, &format, &out).await?,
        Cmd::Inspect => inspect(&sess, level).await?,
    };

    if cli.json {
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        print_human(&out);
    }
    Ok(())
}

// ---------------------------------------------------------------------------

async fn arm(
    sess: &BimSession,
    what: ArmTarget,
    level: Option<&str>,
    fck: f64,
    caa: i64,
) -> Result<Value> {
    match what {
        ArmTarget::Beams   { cover } => arm_category(sess, "beam",   cover, level, fck, caa, beam_reinforce_params).await,
        ArmTarget::Columns { cover } => arm_columns(sess, cover, level, fck, caa).await,
        ArmTarget::Floors  { cover } => arm_category(sess, "floor",  cover, level, fck, caa, floor_reinforce_params).await,
        ArmTarget::Footings { cover } => arm_category(sess, "footing", cover, level, fck, caa, footing_reinforce_params).await,
        ArmTarget::All {} => arm_all(sess, level, fck, caa).await,
    }
}

async fn arm_category(
    sess: &BimSession,
    category: &str,
    cover: f64,
    level: Option<&str>,
    fck: f64,
    caa: i64,
    params_fn: fn(&[u64], f64, f64, i64) -> Value,
) -> Result<Value> {
    // Sem limite de fuel: processa até 10 000 elementos por categoria
    let (ids, total) = sess.fetch_ids(category, level, 10_000).await?;
    if ids.is_empty() {
        return Ok(json!({ "count": 0, "weight_kg": 0.0, "category": category }));
    }

    info!("{category}: {} encontrados (total={total}), enviando reinforce…", ids.len());

    // Uma única chamada `reinforce` em lote — sem loop por elemento
    let params = params_fn(&ids, cover, fck, caa);
    let res = sess.execute("reinforce", params).await?;

    let bars    = res["count"].as_u64().unwrap_or(0);
    let weight  = res["weight_kg"].as_f64().unwrap_or(0.0);
    let removed = res["removed"].as_u64().unwrap_or(0);

    info!("{category}: {bars} barras, {weight:.1} kg");
    Ok(json!({
        "category": category,
        "elements_armed": ids.len(),
        "elements_total": total,
        "bars_created": bars,
        "bars_replaced": removed,
        "weight_kg": weight
    }))
}

async fn arm_columns(sess: &BimSession, cover: f64, level: Option<&str>, fck: f64, caa: i64) -> Result<Value> {
    // Tenta `column` primeiro, depois `structural_column`
    let (cat, ids, total) = match sess.fetch_ids("column", level, 10_000).await {
        Ok((ids, total)) if !ids.is_empty() => ("column", ids, total),
        _ => {
            let (sc_ids, sc_total) = sess.fetch_ids("structural_column", level, 10_000).await?;
            ("structural_column", sc_ids, sc_total)
        }
    };

    if ids.is_empty() {
        return Ok(json!({ "count": 0, "weight_kg": 0.0, "category": cat }));
    }

    let params = column_reinforce_params(&ids, cover, fck, caa);
    let res = sess.execute("reinforce", params).await?;
    Ok(json!({
        "category": cat,
        "elements_armed": ids.len(),
        "elements_total": total,
        "bars_created": res["count"],
        "weight_kg": res["weight_kg"]
    }))
}

async fn arm_all(sess: &BimSession, level: Option<&str>, fck: f64, caa: i64) -> Result<Value> {
    // Sequencial para manter ordem de undo coerente no BIMCraft
    let beams    = arm_category(sess, "beam",    30.0, level, fck, caa, beam_reinforce_params).await?;
    let columns  = arm_columns(sess, 30.0, level, fck, caa).await?;
    let floors   = arm_category(sess, "floor",   25.0, level, fck, caa, floor_reinforce_params).await?;
    let footings = arm_category(sess, "footing", 50.0, level, fck, caa, footing_reinforce_params).await?;

    let total_weight =
        beams["weight_kg"].as_f64().unwrap_or(0.0)
        + columns["weight_kg"].as_f64().unwrap_or(0.0)
        + floors["weight_kg"].as_f64().unwrap_or(0.0)
        + footings["weight_kg"].as_f64().unwrap_or(0.0);

    Ok(json!({
        "beams": beams,
        "columns": columns,
        "floors": floors,
        "footings": footings,
        "total_weight_kg": total_weight
    }))
}

async fn check(sess: &BimSession, category: &str, level: Option<&str>, fck: f64, caa: i64) -> Result<Value> {
    let cats: Vec<&str> = if category == "all" {
        vec!["beam", "column", "floor", "footing"]
    } else {
        vec![category]
    };

    let mut all_notes: Vec<String> = Vec::new();
    for cat in cats {
        let (ids, _) = sess.fetch_ids(cat, level, 10_000).await.unwrap_or_default();
        if ids.is_empty() { continue; }
        let cover = default_cover(cat);
        let params_fn: fn(&[u64], f64, f64, i64) -> Value = match cat {
            "beam" => beam_reinforce_params,
            "column" | "structural_column" => column_reinforce_params,
            "floor" => floor_reinforce_params,
            _ => footing_reinforce_params,
        };
        let mut p = params_fn(&ids, cover, fck, caa);
        p["check"] = json!("NBR 6118");
        p["fck"] = json!(fck);
        p["aggressiveness"] = json!(caa);
        let res = sess.execute("reinforce", p).await?;
        let mut notes = extract_and_group(&res);
        all_notes.append(&mut notes);
    }

    Ok(json!({ "notes": all_notes, "count": all_notes.len() }))
}

async fn export_cmd(sess: &BimSession, format: &str, out: &PathBuf) -> Result<Value> {
    match format {
        "xlsx" => {
            let (bars, weight) = export_project_xlsx(sess, out).await?;
            Ok(json!({
                "exported": out.to_string_lossy(),
                "format": "xlsx",
                "bars": bars,
                "weight_kg": weight
            }))
        }
        _ => Err(anyhow::anyhow!("formato '{format}' não suportado; use 'xlsx'")),
    }
}

async fn inspect(sess: &BimSession, level: Option<&str>) -> Result<Value> {
    let cats = ["beam", "column", "structural_column", "floor", "footing", "rebar"];
    let mut rows = serde_json::Map::new();
    for cat in cats {
        let (_, count) = sess.fetch_ids(cat, level, 1).await.unwrap_or((vec![], 0));
        rows.insert(cat.to_string(), json!(count));
    }
    Ok(Value::Object(rows))
}

fn default_cover(cat: &str) -> f64 {
    match cat {
        "beam" | "column" | "structural_column" => 30.0,
        "floor" => 25.0,
        _ => 50.0,
    }
}

fn print_human(v: &Value) {
    if let Some(obj) = v.as_object() {
        // Resultado de arm_all
        if obj.contains_key("total_weight_kg") {
            println!("\n=== MA-Rebars 2026 — Armação Completa ===");
            for cat in ["beams","columns","floors","footings"] {
                if let Some(c) = obj.get(cat) {
                    println!("  {cat:10}: {} elementos, {} barras, {:.1} kg",
                        c["elements_armed"], c["bars_created"], c["weight_kg"].as_f64().unwrap_or(0.0));
                }
            }
            println!("  {}", "─".repeat(40));
            println!("  Total:      {:.1} kg", obj["total_weight_kg"].as_f64().unwrap_or(0.0));
            return;
        }
        // Resultado simples de arm_category
        if obj.contains_key("bars_created") {
            println!("\n=== MA-Rebars 2026 ===");
            println!("  Categoria : {}", obj.get("category").and_then(Value::as_str).unwrap_or("?"));
            println!("  Elementos : {}/{}", obj["elements_armed"], obj["elements_total"]);
            println!("  Barras    : {}", obj["bars_created"]);
            println!("  Peso      : {:.1} kg", obj["weight_kg"].as_f64().unwrap_or(0.0));
            return;
        }
        // Inspect
        println!("\n=== Resumo Estrutural ===");
        for (k, v) in obj {
            println!("  {k:22}: {v}");
        }
        return;
    }
    // Fallback: JSON pretty
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
}
