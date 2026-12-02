//! MA-Rebars 2026 — Processo nativo em Rust para BIMCraft
//!
//! Arquitetura:
//!   ┌────────────────┐   JSON-RPC / MCP   ┌─────────────────────┐
//!   │  BIMCraft GUI  │◄──────────────────►│  ma-rebars (nativo) │
//!   │  porta 3000    │                    │  este executável    │
//!   └────────────────┘                    └─────────────────────┘
//!
//! Vantagens sobre WASM:
//!   • Sem sandbox de fuel — processa milhares de elementos sem throttle
//!   • Sem double-serialization JSON WASM↔host — tudo em memória nativa
//!   • Paralelismo real via rayon (geometria em N threads)
//!   • Acesso direto a arquivos (XLSX, IFC, CSV) sem permissão de plugin
//!   • UI via stdout / arquivo — qualquer frontend pode consumir
//!   • Pode ser chamado pelo WASM plugin como orquestrador leve (ver plugin.json)

#![warn(clippy::pedantic)]
#![allow(clippy::too_many_arguments)]

mod bim;
mod geometry;
mod nbr;
mod export;
mod cli;

use std::process;
use tracing_subscriber::EnvFilter;

fn main() {
    // Logging: RUST_LOG=debug para verbose
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env()
            .add_directive("ma_rebars=info".parse().unwrap()))
        .with_target(false)
        .init();

    if let Err(e) = cli::run() {
        eprintln!("erro: {e}");
        process::exit(1);
    }
}
