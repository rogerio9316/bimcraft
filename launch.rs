/// bimcraft-launch — abre BIMCraft na porta 3000, registra MCP no Antigravity
/// e (opcionalmente) inicia o bridge stdio para o agente.
///
/// Uso:
///   bimcraft-launch              → só abre BIMCraft e configura MCP
///   bimcraft-launch --mcp        → após abrir, executa bridge stdio (substitui o processo)
///   bimcraft-launch --no-mcp     → só abre, NÃO registra mcp_config.json
///   bimcraft-launch --port 4000  → usa porta alternativa

use std::{
    fs,
    io::{self, Write},
    net::TcpStream,
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

// ─── constantes ──────────────────────────────────────────────────────────────

const DEFAULT_PORT: u16 = 3000;
const BIMCRAFT_EXE: &str = r"D:\Program Files\BIMCraft\bimcraft.exe";
const BIMCRAFT_CLI: &str = r"D:\Program Files\BIMCraft\bimcraft-cli.exe";
/// Timeout máximo aguardando BIMCraft ouvir na porta (segundos)
const WAIT_TIMEOUT_SECS: u64 = 60;
/// Intervalo entre tentativas de conexão
const POLL_INTERVAL_MS: u64 = 500;

// ─── helpers ─────────────────────────────────────────────────────────────────

fn port_open(port: u16) -> bool {
    TcpStream::connect(format!("127.0.0.1:{port}"))
        .map(|s| { let _ = s; true })
        .unwrap_or(false)
}

fn wait_for_port(port: u16) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(WAIT_TIMEOUT_SECS);
    print!("⏳ Aguardando BIMCraft na porta {port}");
    io::stdout().flush().ok();
    while Instant::now() < deadline {
        if port_open(port) {
            println!(" ✓");
            return Ok(());
        }
        print!(".");
        io::stdout().flush().ok();
        thread::sleep(Duration::from_millis(POLL_INTERVAL_MS));
    }
    Err(format!("BIMCraft não respondeu na porta {port} após {WAIT_TIMEOUT_SECS}s"))
}

/// Caminho para mcp_config.json do Antigravity
fn mcp_config_path() -> PathBuf {
    // ~/.gemini/config/mcp_config.json  (padrão global do Antigravity)
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".gemini").join("config").join("mcp_config.json")
}

/// Registra (ou atualiza) o servidor bimcraft no mcp_config.json
fn register_mcp(port: u16, cli_path: &str) -> Result<(), String> {
    let path = mcp_config_path();

    // Lê JSON existente ou começa do zero
    let mut root: serde_json::Value = if path.exists() {
        let raw = fs::read_to_string(&path)
            .map_err(|e| format!("Erro lendo {}: {e}", path.display()))?;
        serde_json::from_str(&raw)
            .unwrap_or_else(|_| serde_json::json!({}))
    } else {
        serde_json::json!({})
    };

    // Garante que mcpServers existe
    if root.get("mcpServers").is_none() {
        root["mcpServers"] = serde_json::json!({});
    }

    // Insere / substitui entrada "bimcraft"
    root["mcpServers"]["bimcraft"] = serde_json::json!({
        "command": cli_path,
        "args": ["mcp", "--connect", port.to_string()]
    });

    // Garante que o diretório existe
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)
            .map_err(|e| format!("Erro criando diretório MCP: {e}"))?;
    }

    let pretty = serde_json::to_string_pretty(&root)
        .map_err(|e| format!("Serialização JSON falhou: {e}"))?;
    fs::write(&path, pretty)
        .map_err(|e| format!("Erro salvando {}: {e}", path.display()))?;

    println!("✅ MCP registrado em {}", path.display());
    Ok(())
}

/// Lança BIMCraft com a porta de controle habilitada (processo detached)
fn launch_bimcraft(port: u16) -> Result<(), String> {
    println!("🚀 Abrindo BIMCraft com porta de controle {port}…");

    // Usa CREATE_NEW_PROCESS_GROUP + DETACHED_PROCESS via flag `creation_flags`
    // para que o BIMCraft continue rodando mesmo após o launcher encerrar.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x00000008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;

        Command::new(BIMCRAFT_EXE)
            .args(["--control", &port.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
            .spawn()
            .map_err(|e| format!("Falha ao abrir BIMCraft: {e}"))?;
    }

    #[cfg(not(windows))]
    {
        Command::new(BIMCRAFT_EXE)
            .args(["--control", &port.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Falha ao abrir BIMCraft: {e}"))?;
    }

    Ok(())
}

/// Substitui este processo pelo bridge stdio (MCP para o Antigravity)
fn exec_mcp_bridge(port: u16, cli_path: &str) -> Result<(), String> {
    println!("🔗 Iniciando bridge MCP stdio (bimcraft-cli mcp --connect {port})…");

    // No Windows não há exec(), então usamos spawn + wait e repassamos o exit code
    let status = Command::new(cli_path)
        .args(["mcp", "--connect", &port.to_string()])
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|e| format!("Falha ao iniciar bridge MCP: {e}"))?;

    std::process::exit(status.code().unwrap_or(1));
}

// ─── main ────────────────────────────────────────────────────────────────────

fn main() {
    let args: Vec<String> = std::env::args().collect();

    // --- parse simples de flags ---
    let run_mcp    = args.iter().any(|a| a == "--mcp");
    let no_mcp_reg = args.iter().any(|a| a == "--no-mcp");
    let no_ui      = args.iter().any(|a| a == "--no-ui");
    let port: u16 = args.windows(2)
        .find(|w| w[0] == "--port")
        .and_then(|w| w[1].parse().ok())
        .unwrap_or(DEFAULT_PORT);

    println!("╔══════════════════════════════════════╗");
    println!("║   BIMCraft Launcher  •  porta {port:<5}  ║");
    println!("╚══════════════════════════════════════╝");

    // 1. Verifica se BIMCraft já está escutando
    if port_open(port) {
        println!("ℹ️  BIMCraft já está rodando na porta {port}.");
    } else {
        // 2. Lança BIMCraft
        if let Err(e) = launch_bimcraft(port) {
            eprintln!("❌ {e}");
            std::process::exit(1);
        }

        // 3. Aguarda porta abrir
        if let Err(e) = wait_for_port(port) {
            eprintln!("❌ {e}");
            std::process::exit(1);
        }
    }

    println!("✅ BIMCraft pronto na porta {port}");

    // 4. Registra MCP no Antigravity (a menos que --no-mcp)
    if !no_mcp_reg {
        if let Err(e) = register_mcp(port, BIMCRAFT_CLI) {
            eprintln!("⚠️  Aviso: não foi possível registrar MCP: {e}");
            // não aborta — BIMCraft já está aberto
        }
    }

    // 5. Se --mcp, troca para o bridge stdio (bloqueia até o agente desconectar)
    if run_mcp {
        if let Err(e) = exec_mcp_bridge(port, BIMCRAFT_CLI) {
            eprintln!("❌ {e}");
            std::process::exit(1);
        }
    } else {
        // Abre a janela gráfica ma-rebars-ui.exe se existir ao lado do launcher
        if !no_ui {
            if let Ok(exe) = std::env::current_exe() {
                if let Some(dir) = exe.parent() {
                    let ui_path = dir.join("ma-rebars-ui.exe");
                    if ui_path.exists() {
                        let _ = Command::new(&ui_path)
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .spawn();
                        println!("🪟 Interface MA-Rebars aberta ({})", ui_path.display());
                    }
                }
            }
        }
        println!();
        println!("💡 Dica: use  bimcraft-launch --mcp  para iniciar o bridge stdio do Antigravity.");
        println!("   Ou adicione em mcp_config.json:");
        println!("   \"command\": \"{BIMCRAFT_CLI}\", \"args\": [\"mcp\",\"--connect\",\"{port}\"]");
    }
}
