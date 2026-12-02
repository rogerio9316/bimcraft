//! MA-Rebars 2026 — Interface Gráfica Nativa Windows (eframe / egui)
//!
//! Conecta em tempo real ao BIMCraft via porta TCP 3000 (`BimSession`) e oferece
//! janelas interativas com abas, sub-diálogos (Armadura de Pele, Ancoragem, Estribos),
//! diagnóstico NBR 6118 ao vivo e seleção granular de elementos a corrigir.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bim;
mod export;
mod geometry;
mod nbr;

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use eframe::egui::{self, Color32, RichText, Rounding, Stroke, Vec2};
use serde_json::{json, Value};

use crate::bim::BimSession;
use crate::export::export_project_xlsx;

// ─── tipos de mensagem UI <-> Worker Tokio ───────────────────────────────────

#[derive(Debug, Clone)]
enum Tab {
    Nbr,
    Beams,
    Columns,
    Floors,
    Footings,
    Export,
}

#[derive(Debug, Clone)]
struct NbrIssueGroup {
    category: String,
    rule_raw: String,
    title_pt: String,
    why_pt: String,
    fix_hint_pt: String,
    element_ids: Vec<u64>,
}

#[derive(Debug, Clone)]
struct DiagResult {
    counts: BTreeMap<String, u64>,
    issues: Vec<NbrIssueGroup>,
}

#[derive(Debug, Clone)]
struct ArmSummary {
    title: String,
    hosts_armed: u64,
    bars_created: u64,
    bars_replaced: u64,
    weight_kg: f64,
    remaining_notes: Vec<String>,
}

enum WorkerCmd {
    Connect(SocketAddr),
    Diagnose { addr: SocketAddr, fck: f64, caa: i64 },
    ApplyFix { addr: SocketAddr, category: String, host_ids: Vec<u64>, params: Value, cover: f64, fck: f64, caa: i64, fix_col_spacing: bool },
    ArmCategory { addr: SocketAddr, category: String, params: Value, cover: f64, fck: f64, caa: i64 },
    ExportXlsx { addr: SocketAddr, out_path: PathBuf },
}

enum WorkerEvent {
    Connected { project: String },
    Disconnected(String),
    Diagnosed(DiagResult),
    Armed(ArmSummary),
    Exported(String),
    Error(String),
}

// ─── configuração estrutural editável nas abas e sub-janelas ─────────────────

#[derive(Clone)]
struct BeamCfg {
    cover: f64,
    bot_count: i64,
    bot_diam: f64,
    top_count: i64,
    top_diam: f64,
    hook_start: f64,
    hook_end: f64,
    stir_diam: f64,
    stir_spacing: f64,
    stir_end_len: f64,
    stir_end_spacing: f64,
    stir_hook: f64,
    use_skin: bool,
    skin_diam: f64,
    skin_spacing: f64,
}

impl Default for BeamCfg {
    fn default() -> Self {
        Self {
            cover: 30.0,
            bot_count: 2,
            bot_diam: 12.0,
            top_count: 2,
            top_diam: 10.0,
            hook_start: 150.0,
            hook_end: 150.0,
            stir_diam: 8.0,
            stir_spacing: 150.0,
            stir_end_len: 500.0,
            stir_end_spacing: 100.0,
            stir_hook: 100.0,
            use_skin: true,
            skin_diam: 8.0,
            skin_spacing: 150.0,
        }
    }
}

#[derive(Clone)]
struct ColumnCfg {
    cover: f64,
    bars_x: i64,
    bars_y: i64,
    bar_diam: f64,
    stir_diam: f64,
    stir_spacing: f64,
    stir_end_len: f64,
    stir_end_spacing: f64,
}

impl Default for ColumnCfg {
    fn default() -> Self {
        Self {
            cover: 30.0,
            bars_x: 2,
            bars_y: 2,
            bar_diam: 12.0,
            stir_diam: 8.0,
            stir_spacing: 150.0,
            stir_end_len: 400.0,
            stir_end_spacing: 100.0,
        }
    }
}

#[derive(Clone)]
struct MeshCfg {
    cover: f64,
    x_diam: f64,
    x_spacing: f64,
    y_diam: f64,
    y_spacing: f64,
    hook: f64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FixStrategy {
    Economica,   // 2 Ø 16 mm + pele
    Reforcada,   // 2 Ø 20 mm + pele
    SomentePele, // mantém 2 Ø 12 mm + pele + cobrimento
    Personalizada,
}

// ─── estado principal da aplicação ───────────────────────────────────────────

struct MaRebarsApp {
    tab: Tab,
    addr_str: String,
    project_name: Option<String>,
    status_msg: String,
    busy: bool,

    // Normas globais
    fck: f64,
    caa: i64,

    // Diagnóstico e correção interativa
    diag: Option<DiagResult>,
    selected_ids: BTreeSet<u64>,
    fix_strategy: FixStrategy,
    fix_skin: bool,
    fix_cover: bool,
    fix_col_spacing: bool,
    last_summary: Option<ArmSummary>,

    // Configurações por categoria
    beam: BeamCfg,
    col: ColumnCfg,
    floor: MeshCfg,
    footing: MeshCfg,
    export_path: String,

    // Sub-janelas modais (estilo Eberick/CAD)
    win_skin: bool,
    win_anchorage: bool,
    win_stirrups: bool,

    // Canal com worker
    cmd_tx: Sender<WorkerCmd>,
    evt_rx: Receiver<WorkerEvent>,
}

impl MaRebarsApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        apply_cad_light_theme(&cc.egui_ctx);

        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCmd>();
        let (evt_tx, evt_rx) = mpsc::channel::<WorkerEvent>();
        let ctx = cc.egui_ctx.clone();

        thread::spawn(move || worker_loop(cmd_rx, evt_tx, ctx));

        let addr_str = "127.0.0.1:3000".to_string();
        if let Ok(addr) = addr_str.parse::<SocketAddr>() {
            let _ = cmd_tx.send(WorkerCmd::Diagnose { addr, fck: 25.0, caa: 2 });
        }

        Self {
            tab: Tab::Nbr,
            addr_str,
            project_name: None,
            status_msg: "Conectando ao BIMCraft na porta 3000...".to_string(),
            busy: true,
            fck: 25.0,
            caa: 2,
            diag: None,
            selected_ids: BTreeSet::new(),
            fix_strategy: FixStrategy::Economica,
            fix_skin: true,
            fix_cover: true,
            fix_col_spacing: true,
            last_summary: None,
            beam: BeamCfg::default(),
            col: ColumnCfg::default(),
            floor: MeshCfg { cover: 25.0, x_diam: 10.0, x_spacing: 150.0, y_diam: 10.0, y_spacing: 150.0, hook: 0.0 },
            footing: MeshCfg { cover: 50.0, x_diam: 16.0, x_spacing: 150.0, y_diam: 16.0, y_spacing: 150.0, hook: 150.0 },
            export_path: "D:\\Geist\\Bimcraft\\quadro_armacao.xlsx".to_string(),
            win_skin: false,
            win_anchorage: false,
            win_stirrups: false,
            cmd_tx,
            evt_rx,
        }
    }

    fn parsed_addr(&self) -> Option<SocketAddr> {
        self.addr_str.trim().parse().ok()
    }

    fn poll_events(&mut self) {
        while let Ok(evt) = self.evt_rx.try_recv() {
            match evt {
                WorkerEvent::Connected { project } => {
                    self.project_name = Some(project.clone());
                    self.status_msg = format!("Conectado ao projeto: {project}");
                    self.busy = false;
                }
                WorkerEvent::Disconnected(err) => {
                    self.project_name = None;
                    self.status_msg = format!("Desconectado: {err}");
                    self.busy = false;
                }
                WorkerEvent::Diagnosed(d) => {
                    self.selected_ids.clear();
                    for g in &d.issues {
                        for &id in &g.element_ids {
                            self.selected_ids.insert(id);
                        }
                    }
                    let n_issues = d.issues.len();
                    let n_elems = self.selected_ids.len();
                    self.diag = Some(d);
                    self.status_msg = if n_issues == 0 {
                        "Diagnóstico concluído: projeto 100% conforme com a NBR 6118.".to_string()
                    } else {
                        format!("Diagnóstico: {n_issues} regra(s) em {n_elems} elemento(s) precisam de ajuste.")
                    };
                    self.busy = false;
                }
                WorkerEvent::Armed(s) => {
                    self.status_msg = format!(
                        "{}: {} elementos, {} barras, {:.2} kg ({} notas NBR).",
                        s.title, s.hosts_armed, s.bars_created, s.weight_kg, s.remaining_notes.len()
                    );
                    self.last_summary = Some(s);
                    self.busy = false;
                }
                WorkerEvent::Exported(path) => {
                    self.status_msg = format!("Quadro de aço exportado com sucesso: {path}");
                    self.busy = false;
                }
                WorkerEvent::Error(e) => {
                    self.status_msg = format!("Erro: {e}");
                    self.busy = false;
                }
            }
        }
    }
}

// ─── loop de UI (eframe::App) ─────────────────────────────────────────────────

impl eframe::App for MaRebarsApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_events();

        // Barra superior: título, conexão e abas estilo CAD
        egui::TopBottomPanel::top("top_bar").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.heading(RichText::new("MA-Rebars 2026 — Detalhamento & NBR 6118").strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_enabled(!self.busy, egui::Button::new("Reconectar")).clicked() {
                        if let Some(addr) = self.parsed_addr() {
                            self.busy = true;
                            let _ = self.cmd_tx.send(WorkerCmd::Connect(addr));
                        }
                    }
                    ui.add(egui::TextEdit::singleline(&mut self.addr_str).desired_width(120.0));
                    ui.label("Porta:");
                    let badge = match &self.project_name {
                        Some(p) => RichText::new(format!("● {p}")).color(Color32::from_rgb(22, 128, 57)),
                        None => RichText::new("● Desconectado").color(Color32::from_rgb(185, 28, 28)),
                    };
                    ui.label(badge);
                });
            });

            ui.separator();

            // Barra de Abas (estilo Detalhamento [Vigas])
            ui.horizontal(|ui| {
                tab_btn(ui, &mut self.tab, Tab::Nbr, "NBR 6118 (Correções)");
                tab_btn(ui, &mut self.tab, Tab::Beams, "Vigas");
                tab_btn(ui, &mut self.tab, Tab::Columns, "Pilares");
                tab_btn(ui, &mut self.tab, Tab::Floors, "Lajes");
                tab_btn(ui, &mut self.tab, Tab::Footings, "Sapatas");
                tab_btn(ui, &mut self.tab, Tab::Export, "Quadro (.xlsx)");
            });
            ui.add_space(2.0);
        });

        // Barra inferior de status
        egui::TopBottomPanel::bottom("status_bar").show(ctx, |ui| {
            ui.add_space(3.0);
            ui.horizontal(|ui| {
                if self.busy {
                    ui.spinner();
                }
                ui.label(&self.status_msg);
            });
            ui.add_space(3.0);
        });

        // Conteúdo principal da aba selecionada
        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                match self.tab {
                    Tab::Nbr => self.draw_nbr_tab(ui),
                    Tab::Beams => self.draw_beams_tab(ui),
                    Tab::Columns => self.draw_columns_tab(ui),
                    Tab::Floors => self.draw_mesh_tab(ui, true),
                    Tab::Footings => self.draw_mesh_tab(ui, false),
                    Tab::Export => self.draw_export_tab(ui),
                }
            });
        });

        // Sub-janelas modais flutuantes (como na imagem de referência)
        self.draw_subwindows(ctx);
    }
}

impl MaRebarsApp {
    fn draw_nbr_tab(&mut self, ui: &mut egui::Ui) {
        // Parâmetros da norma + botão Diagnosticar
        group_box(ui, "Parâmetros Normativos (NBR 6118)", |ui| {
            ui.horizontal(|ui| {
                ui.label("fck (MPa):");
                ui.add(egui::DragValue::new(&mut self.fck).range(15.0..=90.0).speed(1.0));
                ui.add_space(16.0);
                ui.label("Classe de Agressividade (CAA):");
                egui::ComboBox::from_id_salt("nbr_caa")
                    .selected_text(format!("CAA {}", self.caa))
                    .show_ui(ui, |ui| {
                        for c in 1..=4 {
                            ui.selectable_value(&mut self.caa, c, format!("CAA {c}"));
                        }
                    });
                ui.add_space(16.0);
                if ui.add_enabled(!self.busy, egui::Button::new("Diagnosticar Projeto Aberto")).clicked() {
                    if let Some(addr) = self.parsed_addr() {
                        self.busy = true;
                        self.status_msg = "Verificando conformidade NBR 6118...".to_string();
                        let _ = self.cmd_tx.send(WorkerCmd::Diagnose { addr, fck: self.fck, caa: self.caa });
                    }
                }
            });
        });

        ui.add_space(6.0);

        // Resumo quantitativo do modelo
        if let Some(diag) = self.diag.clone() {
            group_box(ui, "Elementos Encontrados no Projeto", |ui| {
                ui.horizontal(|ui| {
                    for (label, key) in [("Vigas", "beam"), ("Pilares", "structural_column"), ("Lajes", "floor"), ("Sapatas", "footing"), ("Barras", "rebar")] {
                        let v = diag.counts.get(key).copied().unwrap_or(0);
                        ui.label(RichText::new(format!("{label}: {v}")).strong());
                        ui.add_space(14.0);
                    }
                });
            });

            ui.add_space(6.0);

            if diag.issues.is_empty() {
                group_box(ui, "Resultado da Verificação", |ui| {
                    ui.colored_label(
                        Color32::from_rgb(22, 128, 57),
                        RichText::new("Nenhuma não-conformidade encontrada na NBR 6118.").strong(),
                    );
                });
            } else {
                // Lista de não-conformidades com checkboxes por elemento
                group_box(ui, "Não-Conformidades Encontradas (selecione os elementos para corrigir)", |ui| {
                    ui.horizontal(|ui| {
                        if ui.button("Marcar Todos").clicked() {
                            for g in &diag.issues {
                                for &id in &g.element_ids { self.selected_ids.insert(id); }
                            }
                        }
                        if ui.button("Desmarcar Todos").clicked() {
                            self.selected_ids.clear();
                        }
                        ui.label(format!("{} elemento(s) selecionado(s)", self.selected_ids.len()));
                    });
                    ui.separator();

                    for g in &diag.issues {
                        ui.label(RichText::new(&g.title_pt).strong().color(Color32::from_rgb(180, 83, 9)));
                        ui.label(format!("Por que ocorre: {}", g.why_pt));
                        ui.label(format!("Recomendação: {}", g.fix_hint_pt));
                        ui.horizontal_wrapped(|ui| {
                            for &id in &g.element_ids {
                                let mut checked = self.selected_ids.contains(&id);
                                if ui.checkbox(&mut checked, format!("{} {id}", cat_pt(&g.category))).changed() {
                                    if checked { self.selected_ids.insert(id); } else { self.selected_ids.remove(&id); }
                                }
                            }
                        });
                        ui.add_space(6.0);
                    }
                });

                ui.add_space(6.0);

                // Painel de Opções de Correção (onde o usuário escolhe exatamente o que aplicar)
                group_box(ui, "Opções de Correção (Escolha como corrigir)", |ui| {
                    ui.horizontal(|ui| {
                        ui.radio_value(&mut self.fix_strategy, FixStrategy::Economica, "Econômica (2 Ø 16 mm inf.)");
                        ui.radio_value(&mut self.fix_strategy, FixStrategy::Reforcada, "Reforçada (2 Ø 20 mm inf.)");
                        ui.radio_value(&mut self.fix_strategy, FixStrategy::SomentePele, "Manter bitola (só pele/cobrimento)");
                        ui.radio_value(&mut self.fix_strategy, FixStrategy::Personalizada, "Personalizada (usar aba Vigas)");
                    });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut self.fix_skin, "Adicionar armadura de pele (Vigas > 600 mm)");
                        if ui.button("Armadura de pele...").clicked() {
                            self.win_skin = true;
                        }
                        ui.add_space(12.0);
                        ui.checkbox(&mut self.fix_cover, "Ajustar cobrimento mínimo pela CAA (Tabela 7.2)");
                    });
                    ui.checkbox(&mut self.fix_col_spacing, "Pilares: barra intermediária na face > 350 mm (NBR 18.4.2.2 ≤ 300 mm)");

                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let can_apply = !self.busy && !self.selected_ids.is_empty();
                        if ui.add_enabled(can_apply, egui::Button::new(RichText::new("Aplicar Correções nos Selecionados").strong())).clicked() {
                            self.apply_selected_fixes();
                        }
                        if ui.add_enabled(!self.busy, egui::Button::new("Re-verificar NBR 6118")).clicked() {
                            if let Some(addr) = self.parsed_addr() {
                                self.busy = true;
                                let _ = self.cmd_tx.send(WorkerCmd::Diagnose { addr, fck: self.fck, caa: self.caa });
                            }
                        }
                    });
                });
            }
        }

        // Resultado da última aplicação
        if let Some(sum) = &self.last_summary {
            ui.add_space(6.0);
            group_box(ui, "Última Operação Executada", |ui| {
                ui.label(format!(
                    "{} — {} elementos | {} barras geradas ({} substituídas) | Peso: {:.2} kg",
                    sum.title, sum.hosts_armed, sum.bars_created, sum.bars_replaced, sum.weight_kg
                ));
                if sum.remaining_notes.is_empty() {
                    ui.colored_label(Color32::from_rgb(22, 128, 57), "Nenhuma não-conformidade pendente.");
                } else {
                    ui.colored_label(Color32::from_rgb(180, 83, 9), format!("{} aviso(s) restante(s):", sum.remaining_notes.len()));
                    for n in sum.remaining_notes.iter().take(6) {
                        ui.label(format!("• {n}"));
                    }
                }
            });
        }
    }

    fn apply_selected_fixes(&mut self) {
        let Some(addr) = self.parsed_addr() else { return };
        let Some(diag) = &self.diag else { return };

        // Agrupa os IDs selecionados por categoria
        let mut by_cat: BTreeMap<String, Vec<u64>> = BTreeMap::new();
        for g in &diag.issues {
            for &id in &g.element_ids {
                if self.selected_ids.contains(&id) {
                    by_cat.entry(g.category.clone()).or_default().push(id);
                }
            }
        }

        let (bot_count, bot_diam) = match self.fix_strategy {
            FixStrategy::Economica => (2, 16.0),
            FixStrategy::Reforcada => (2, 20.0),
            FixStrategy::SomentePele => (self.beam.bot_count, self.beam.bot_diam),
            FixStrategy::Personalizada => (self.beam.bot_count, self.beam.bot_diam),
        };

        for (cat, mut ids) in by_cat {
            ids.sort_unstable();
            ids.dedup();
            let base_cover = match cat.as_str() { "floor" => 25.0, "footing" => 50.0, _ => 30.0 };
            let cover = if self.fix_cover { min_cover_nbr(&cat, self.caa).max(base_cover) } else { base_cover };

            let mut params = match cat.as_str() {
                "beam" => {
                    let mut p = json!({
                        "grade": "CA-50", "grade_stirrup": "CA-60", "clearance": 20,
                        "bottom": { "count": bot_count, "diameter": bot_diam,
                                    "hook": { "start": self.beam.hook_start, "end": self.beam.hook_end } },
                        "top": { "count": self.beam.top_count, "diameter": self.beam.top_diam,
                                 "hook": { "start": self.beam.hook_start, "end": self.beam.hook_end } },
                        "stirrup": { "diameter": self.beam.stir_diam, "spacing": self.beam.stir_spacing,
                                     "ends": { "length": self.beam.stir_end_len, "spacing": self.beam.stir_end_spacing },
                                     "hook": self.beam.stir_hook }
                    });
                    if self.fix_skin {
                        p["skin"] = json!({ "diameter": self.beam.skin_diam, "spacing": self.beam.skin_spacing });
                    }
                    p
                }
                "floor" => json!({
                    "grade": "CA-50", "clearance": 20,
                    "bottom": { "x": { "diameter": self.floor.x_diam, "spacing": self.floor.x_spacing },
                                "y": { "diameter": self.floor.y_diam, "spacing": self.floor.y_spacing } },
                    "top":    { "x": { "diameter": 8.0, "spacing": 200.0 },
                                "y": { "diameter": 8.0, "spacing": 200.0 } }
                }),
                _ => json!({
                    "grade": "CA-50", "grade_stirrup": "CA-60", "clearance": 20,
                    "bars": { "diameter": 16.0, "x": self.col.bars_x, "y": self.col.bars_y },
                    "stirrup": { "diameter": self.col.stir_diam, "spacing": self.col.stir_spacing,
                                 "ends": { "length": self.col.stir_end_len, "spacing": self.col.stir_end_spacing }, "hook": 100 }
                }),
            };
            params["check"] = json!("NBR 6118");
            params["fck"] = json!(self.fck);
            params["aggressiveness"] = json!(self.caa.clamp(1, 4));

            self.busy = true;
            self.status_msg = format!("Aplicando correções em {} elemento(s) ({cat})...", ids.len());
            let _ = self.cmd_tx.send(WorkerCmd::ApplyFix {
                addr,
                category: cat,
                host_ids: ids,
                params,
                cover,
                fck: self.fck,
                caa: self.caa,
                fix_col_spacing: self.fix_col_spacing,
            });
        }
    }

    fn draw_beams_tab(&mut self, ui: &mut egui::Ui) {
        ui.columns(2, |cols| {
            group_box(&mut cols[0], "Armadura Longitudinal", |ui| {
                ui.horizontal(|ui| {
                    ui.label("Cobrimento (mm):");
                    ui.add(egui::DragValue::new(&mut self.beam.cover).range(15.0..=80.0));
                });
                ui.horizontal(|ui| {
                    ui.label("Inferior: qtd");
                    ui.add(egui::DragValue::new(&mut self.beam.bot_count).range(2..=12));
                    ui.label("Ø (mm)");
                    diam_combo(ui, "beam_bot_d", &mut self.beam.bot_diam, &[8.0, 10.0, 12.0, 16.0, 20.0, 25.0]);
                });
                ui.horizontal(|ui| {
                    ui.label("Superior: qtd");
                    ui.add(egui::DragValue::new(&mut self.beam.top_count).range(2..=12));
                    ui.label("Ø (mm)");
                    diam_combo(ui, "beam_top_d", &mut self.beam.top_diam, &[8.0, 10.0, 12.0, 16.0, 20.0]);
                });
                ui.add_space(6.0);
                ui.checkbox(&mut self.beam.use_skin, "Usar armadura de pele em vigas > 600 mm");
            });

            group_box(&mut cols[1], "Sub-janelas de Detalhamento", |ui| {
                ui.vertical(|ui| {
                    if ui.button("Armadura de pele...").clicked() { self.win_skin = true; }
                    if ui.button("Ancoragem / Ganchos...").clicked() { self.win_anchorage = true; }
                    if ui.button("Estribos / Otimização...").clicked() { self.win_stirrups = true; }
                });
            });
        });

        ui.add_space(8.0);
        if ui.add_enabled(!self.busy, egui::Button::new(RichText::new("Armar Todas as Vigas").strong())).clicked() {
            if let Some(addr) = self.parsed_addr() {
                let mut p = json!({
                    "grade": "CA-50", "grade_stirrup": "CA-60", "clearance": 20,
                    "bottom": { "count": self.beam.bot_count, "diameter": self.beam.bot_diam,
                                "hook": { "start": self.beam.hook_start, "end": self.beam.hook_end } },
                    "top": { "count": self.beam.top_count, "diameter": self.beam.top_diam,
                             "hook": { "start": self.beam.hook_start, "end": self.beam.hook_end } },
                    "stirrup": { "diameter": self.beam.stir_diam, "spacing": self.beam.stir_spacing,
                                 "ends": { "length": self.beam.stir_end_len, "spacing": self.beam.stir_end_spacing },
                                 "hook": self.beam.stir_hook },
                    "check": "NBR 6118", "fck": self.fck, "aggressiveness": self.caa
                });
                if self.beam.use_skin {
                    p["skin"] = json!({ "diameter": self.beam.skin_diam, "spacing": self.beam.skin_spacing });
                }
                self.busy = true;
                let _ = self.cmd_tx.send(WorkerCmd::ArmCategory {
                    addr, category: "beam".to_string(), params: p, cover: self.beam.cover, fck: self.fck, caa: self.caa,
                });
            }
        }
    }

    fn draw_columns_tab(&mut self, ui: &mut egui::Ui) {
        group_box(ui, "Pilares (structural_column)", |ui| {
            ui.horizontal(|ui| {
                ui.label("Cobrimento (mm):");
                ui.add(egui::DragValue::new(&mut self.col.cover).range(20.0..=80.0));
                ui.label("Barras X:");
                ui.add(egui::DragValue::new(&mut self.col.bars_x).range(2..=12));
                ui.label("Barras Y:");
                ui.add(egui::DragValue::new(&mut self.col.bars_y).range(2..=12));
                ui.label("Bitola (mm):");
                diam_combo(ui, "col_d", &mut self.col.bar_diam, &[10.0, 12.0, 16.0, 20.0, 25.0]);
            });
            ui.horizontal(|ui| {
                ui.label("Estribo Ø (mm):");
                diam_combo(ui, "col_st_d", &mut self.col.stir_diam, &[5.0, 6.3, 8.0, 10.0]);
                ui.label("Espaçamento (mm):");
                ui.add(egui::DragValue::new(&mut self.col.stir_spacing).range(50.0..=300.0));
            });
        });
        ui.add_space(8.0);
        if ui.add_enabled(!self.busy, egui::Button::new(RichText::new("Armar Todos os Pilares").strong())).clicked() {
            if let Some(addr) = self.parsed_addr() {
                let p = json!({
                    "grade": "CA-50", "grade_stirrup": "CA-60", "clearance": 20,
                    "bars": { "diameter": self.col.bar_diam, "x": self.col.bars_x, "y": self.col.bars_y },
                    "stirrup": { "diameter": self.col.stir_diam, "spacing": self.col.stir_spacing,
                                 "ends": { "length": self.col.stir_end_len, "spacing": self.col.stir_end_spacing }, "hook": 100 },
                    "check": "NBR 6118", "fck": self.fck, "aggressiveness": self.caa
                });
                self.busy = true;
                let _ = self.cmd_tx.send(WorkerCmd::ArmCategory {
                    addr, category: "structural_column".to_string(), params: p, cover: self.col.cover, fck: self.fck, caa: self.caa,
                });
            }
        }
    }

    fn draw_mesh_tab(&mut self, ui: &mut egui::Ui, is_floor: bool) {
        let title = if is_floor { "Malha de Lajes" } else { "Malha de Sapatas" };
        let cfg = if is_floor { &mut self.floor } else { &mut self.footing };
        group_box(ui, title, |ui| {
            ui.horizontal(|ui| {
                ui.label("Cobrimento (mm):");
                ui.add(egui::DragValue::new(&mut cfg.cover).range(15.0..=100.0));
            });
            ui.horizontal(|ui| {
                ui.label("Direção X: Ø");
                diam_combo(ui, if is_floor { "fl_xd" } else { "ft_xd" }, &mut cfg.x_diam, &[8.0, 10.0, 12.0, 16.0, 20.0]);
                ui.label("c/ (mm)");
                ui.add(egui::DragValue::new(&mut cfg.x_spacing).range(50.0..=350.0));
            });
            ui.horizontal(|ui| {
                ui.label("Direção Y: Ø");
                diam_combo(ui, if is_floor { "fl_yd" } else { "ft_yd" }, &mut cfg.y_diam, &[8.0, 10.0, 12.0, 16.0, 20.0]);
                ui.label("c/ (mm)");
                ui.add(egui::DragValue::new(&mut cfg.y_spacing).range(50.0..=350.0));
            });
        });
        ui.add_space(8.0);
        let btn_lbl = if is_floor { "Armar Todas as Lajes" } else { "Armar Todas as Sapatas" };
        if ui.add_enabled(!self.busy, egui::Button::new(RichText::new(btn_lbl).strong())).clicked() {
            if let Some(addr) = self.parsed_addr() {
                let (cat, p, cov) = if is_floor {
                    ("floor", json!({
                        "grade": "CA-50", "clearance": 20,
                        "bottom": { "x": { "diameter": self.floor.x_diam, "spacing": self.floor.x_spacing },
                                    "y": { "diameter": self.floor.y_diam, "spacing": self.floor.y_spacing } },
                        "top": { "x": { "diameter": 8.0, "spacing": 200.0 }, "y": { "diameter": 8.0, "spacing": 200.0 } },
                        "check": "NBR 6118", "fck": self.fck, "aggressiveness": self.caa
                    }), self.floor.cover)
                } else {
                    ("footing", json!({
                        "grade": "CA-50", "clearance": 25,
                        "mesh": { "x": { "diameter": self.footing.x_diam, "spacing": self.footing.x_spacing },
                                  "y": { "diameter": self.footing.y_diam, "spacing": self.footing.y_spacing },
                                  "hook": self.footing.hook },
                        "check": "NBR 6118", "fck": self.fck, "aggressiveness": self.caa
                    }), self.footing.cover)
                };
                self.busy = true;
                let _ = self.cmd_tx.send(WorkerCmd::ArmCategory {
                    addr, category: cat.to_string(), params: p, cover: cov, fck: self.fck, caa: self.caa,
                });
            }
        }
    }

    fn draw_export_tab(&mut self, ui: &mut egui::Ui) {
        group_box(ui, "Exportação Direta de Quadro de Aço (.xlsx)", |ui| {
            ui.horizontal(|ui| {
                ui.label("Caminho de saída:");
                ui.add(egui::TextEdit::singleline(&mut self.export_path).desired_width(420.0));
            });
            ui.add_space(6.0);
            if ui.add_enabled(!self.busy, egui::Button::new(RichText::new("Gerar Planilha XLSX").strong())).clicked() {
                if let Some(addr) = self.parsed_addr() {
                    self.busy = true;
                    let _ = self.cmd_tx.send(WorkerCmd::ExportXlsx {
                        addr,
                        out_path: PathBuf::from(self.export_path.trim()),
                    });
                }
            }
        });
    }

    /// Sub-janelas flutuantes (Armadura de pele, Ancoragem, Estribos).
    fn draw_subwindows(&mut self, ctx: &egui::Context) {
        if self.win_skin {
            let mut open = self.win_skin;
            egui::Window::new("Armadura de Pele (NBR 6118 17.3.5.2.3)")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.label("Obrigatória para vigas com altura superior a 600 mm (0,10% por face).");
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.label("Bitola (mm):");
                        diam_combo(ui, "skin_d", &mut self.beam.skin_diam, &[6.3, 8.0, 10.0, 12.0]);
                    });
                    ui.horizontal(|ui| {
                        ui.label("Espaçamento (mm):");
                        ui.add(egui::DragValue::new(&mut self.beam.skin_spacing).range(50.0..=250.0));
                    });
                    ui.add_space(8.0);
                    if ui.button("OK").clicked() {
                        self.win_skin = false;
                    }
                });
            self.win_skin = open && self.win_skin;
        }

        if self.win_anchorage {
            let mut open = self.win_anchorage;
            egui::Window::new("Ancoragem / Ganchos")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Gancho início (mm):");
                        ui.add(egui::DragValue::new(&mut self.beam.hook_start).range(0.0..=400.0));
                    });
                    ui.horizontal(|ui| {
                        ui.label("Gancho fim (mm):");
                        ui.add(egui::DragValue::new(&mut self.beam.hook_end).range(0.0..=400.0));
                    });
                    ui.add_space(8.0);
                    if ui.button("OK").clicked() {
                        self.win_anchorage = false;
                    }
                });
            self.win_anchorage = open && self.win_anchorage;
        }

        if self.win_stirrups {
            let mut open = self.win_stirrups;
            egui::Window::new("Estribos / Otimização")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Bitola estribo (mm):");
                        diam_combo(ui, "stir_d", &mut self.beam.stir_diam, &[5.0, 6.3, 8.0, 10.0]);
                    });
                    ui.horizontal(|ui| {
                        ui.label("Espaçamento vão (mm):");
                        ui.add(egui::DragValue::new(&mut self.beam.stir_spacing).range(50.0..=300.0));
                    });
                    ui.horizontal(|ui| {
                        ui.label("Trecho apoios (mm):");
                        ui.add(egui::DragValue::new(&mut self.beam.stir_end_len).range(0.0..=1500.0));
                    });
                    ui.horizontal(|ui| {
                        ui.label("Espaçamento apoios (mm):");
                        ui.add(egui::DragValue::new(&mut self.beam.stir_end_spacing).range(50.0..=250.0));
                    });
                    ui.add_space(8.0);
                    if ui.button("OK").clicked() {
                        self.win_stirrups = false;
                    }
                });
            self.win_stirrups = open && self.win_stirrups;
        }
    }
}

// ─── worker Tokio em background ──────────────────────────────────────────────

fn worker_loop(rx: Receiver<WorkerCmd>, tx: Sender<WorkerEvent>, ctx: egui::Context) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    while let Ok(cmd) = rx.recv() {
        let evt = rt.block_on(handle_cmd(cmd));
        let _ = tx.send(evt);
        ctx.request_repaint();
    }
}

async fn handle_cmd(cmd: WorkerCmd) -> WorkerEvent {
    match cmd {
        WorkerCmd::Connect(addr) => match BimSession::connect(addr).await {
            Ok(sess) => match sess.hello().await {
                Ok(h) => WorkerEvent::Connected {
                    project: h["project"].as_str().unwrap_or("Projeto").to_string(),
                },
                Err(e) => WorkerEvent::Disconnected(e.to_string()),
            },
            Err(e) => WorkerEvent::Disconnected(e.to_string()),
        },
        WorkerCmd::Diagnose { addr, fck, caa } => match run_diagnose(addr, fck, caa).await {
            Ok(d) => WorkerEvent::Diagnosed(d),
            Err(e) => WorkerEvent::Error(e.to_string()),
        },
        WorkerCmd::ApplyFix { addr, category, host_ids, params, cover, fck, caa, fix_col_spacing } => {
            let res = if fix_col_spacing && (category == "structural_column" || category == "column") {
                run_reinforce_columns_auto(addr, &category, &host_ids, params, cover, fck, caa).await
            } else {
                run_reinforce(addr, &category, &host_ids, params, cover, fck, caa, "Correção Aplicada").await
            };
            match res {
                Ok(s) => WorkerEvent::Armed(s),
                Err(e) => WorkerEvent::Error(e.to_string()),
            }
        }
        WorkerCmd::ArmCategory { addr, category, params, cover, fck, caa } => {
            match BimSession::connect(addr).await {
                Ok(sess) => match sess.fetch_ids(&category, None, 10_000).await {
                    Ok((ids, _)) if !ids.is_empty() => {
                        match run_reinforce(addr, &category, &ids, params, cover, fck, caa, &format!("Armação ({category})")).await {
                            Ok(s) => WorkerEvent::Armed(s),
                            Err(e) => WorkerEvent::Error(e.to_string()),
                        }
                    }
                    Ok(_) => WorkerEvent::Error(format!("Nenhum elemento `{category}` encontrado.")),
                    Err(e) => WorkerEvent::Error(e.to_string()),
                },
                Err(e) => WorkerEvent::Error(e.to_string()),
            }
        }
        WorkerCmd::ExportXlsx { addr, out_path } => match BimSession::connect(addr).await {
            Ok(sess) => match export_project_xlsx(&sess, &out_path).await {
                Ok((bars, weight)) => WorkerEvent::Exported(format!(
                    "{} ({bars} barras, {weight:.2} kg)",
                    out_path.display()
                )),
                Err(e) => WorkerEvent::Error(e.to_string()),
            },
            Err(e) => WorkerEvent::Error(e.to_string()),
        },
    }
}

async fn run_diagnose(addr: SocketAddr, fck: f64, caa: i64) -> anyhow::Result<DiagResult> {
    let sess = BimSession::connect(addr).await?;
    let mut counts = BTreeMap::new();
    for cat in ["beam", "structural_column", "floor", "footing", "rebar"] {
        let (_, total) = sess.fetch_ids(cat, None, 1).await.unwrap_or((vec![], 0));
        counts.insert(cat.to_string(), total);
    }

    let mut issues = Vec::new();
    for cat in ["beam", "structural_column", "floor", "footing"] {
        let (ids, _) = sess.fetch_ids(cat, None, 10_000).await.unwrap_or((vec![], 0));
        if ids.is_empty() { continue; }
        let mut req = match cat {
            "beam" => geometry::beam_reinforce_params(&ids, 30.0, fck, caa),
            "structural_column" => geometry::column_reinforce_params(&ids, 30.0, fck, caa),
            "floor" => geometry::floor_reinforce_params(&ids, 25.0, fck, caa),
            _ => geometry::footing_reinforce_params(&ids, 50.0, fck, caa),
        };
        req["check"] = json!("NBR 6118");
        req["fck"] = json!(fck);
        req["aggressiveness"] = json!(caa.clamp(1, 4));
        if let Ok(res) = sess.execute("reinforce", req).await {
            if let Some(notes) = res["notes"].as_array() {
                group_notes_into_issues(cat, notes, &mut issues);
            }
        }
    }

    Ok(DiagResult { counts, issues })
}

async fn run_reinforce(
    addr: SocketAddr,
    category: &str,
    ids: &[u64],
    mut params: Value,
    cover: f64,
    fck: f64,
    caa: i64,
    title: &str,
) -> anyhow::Result<ArmSummary> {
    let sess = BimSession::connect(addr).await?;
    params["hosts"] = crate::bim::ids_to_json(ids);
    params["cover"] = json!({ "top": cover, "bottom": cover, "sides": cover });
    params["check"] = json!("NBR 6118");
    params["fck"] = json!(fck);
    params["aggressiveness"] = json!(caa.clamp(1, 4));

    let res = sess.execute("reinforce", params).await?;
    let notes = res["notes"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect())
        .unwrap_or_default();

    Ok(ArmSummary {
        title: title.to_string(),
        hosts_armed: res["hosts"].as_u64().unwrap_or(ids.len() as u64),
        bars_created: res["count"].as_u64().unwrap_or(0),
        bars_replaced: res["removed"].as_u64().unwrap_or(0),
        weight_kg: res["weight_kg"].as_f64().unwrap_or(0.0),
        remaining_notes: notes,
    })
}

/// Agrupa pilares por dimensões (width/depth > 350 mm) e aplica 3 barras na face maior
/// com estribo suplementar (`ties`) para atender NBR 6118 18.4.2.2 (<= 300 mm).
async fn run_reinforce_columns_auto(
    addr: SocketAddr,
    category: &str,
    ids: &[u64],
    base_params: Value,
    cover: f64,
    fck: f64,
    caa: i64,
) -> anyhow::Result<ArmSummary> {
    let sess = BimSession::connect(addr).await?;
    let elems = sess.fetch_elements(category, None, 10_000).await?;
    let wanted: BTreeSet<u64> = ids.iter().copied().collect();

    let mut groups: BTreeMap<(i64, i64), Vec<u64>> = BTreeMap::new();
    for el in &elems {
        let Some(id) = el["id"].as_u64() else { continue };
        if !wanted.contains(&id) { continue; }
        let w = el["width"].as_f64().unwrap_or(150.0);
        let d = el["depth"].as_f64().unwrap_or(150.0);
        let nx = if w > 350.0 { 3 } else { 2 };
        let ny = if d > 350.0 { 3 } else { 2 };
        groups.entry((nx, ny)).or_default().push(id);
    }

    let mut total = ArmSummary {
        title: "Correção Aplicada (Pilares)".to_string(),
        hosts_armed: 0,
        bars_created: 0,
        bars_replaced: 0,
        weight_kg: 0.0,
        remaining_notes: Vec::new(),
    };

    for ((nx, ny), g_ids) in groups {
        let mut p = base_params.clone();
        let diam = p["bars"]["diameter"].as_f64().unwrap_or(16.0);
        p["bars"] = json!({ "diameter": diam, "x": nx, "y": ny });
        if nx > 2 || ny > 2 {
            p["ties"] = json!({ "diameter": 8, "hook": 100 });
        }
        let s = run_reinforce(addr, category, &g_ids, p, cover, fck, caa, "Pilares").await?;
        total.hosts_armed += s.hosts_armed;
        total.bars_created += s.bars_created;
        total.bars_replaced += s.bars_replaced;
        total.weight_kg += s.weight_kg;
        total.remaining_notes.extend(s.remaining_notes);
    }

    Ok(total)
}

fn group_notes_into_issues(cat: &str, notes: &[Value], out: &mut Vec<NbrIssueGroup>) {
    let mut map: BTreeMap<String, BTreeSet<u64>> = BTreeMap::new();
    for n in notes {
        let Some(s) = n.as_str() else { continue };
        if let Some(pos) = s.rfind(" (for the ") {
            let rule = s[..pos].to_string();
            let tail = s[pos + 10..].trim_end_matches(')');
            if let Some(id) = tail.split_whitespace().last().and_then(|t| t.parse::<u64>().ok()) {
                map.entry(rule).or_default().insert(id);
            }
        }
    }
    for (rule, ids) in map {
        let (title_pt, why_pt, fix_hint_pt) = explain_rule(&rule);
        out.push(NbrIssueGroup {
            category: cat.to_string(),
            rule_raw: rule,
            title_pt: title_pt.to_string(),
            why_pt: why_pt.to_string(),
            fix_hint_pt: fix_hint_pt.to_string(),
            element_ids: ids.into_iter().collect(),
        });
    }
}

fn explain_rule(rule: &str) -> (&'static str, &'static str, &'static str) {
    if rule.contains("17.3.5.2.3") {
        (
            "NBR 6118 17.3.5.2.3 — Armadura de Pele (Vigas > 600 mm)",
            "Vigas com altura superior a 600 mm exigem barras de pele nas duas faces laterais (0,10% por face).",
            "Marque 'Adicionar armadura de pele' (ex.: Ø 8 mm c/ 150 mm).",
        )
    } else if rule.contains("17.3.5.2") {
        (
            "NBR 6118 17.3.5.2 — Armadura Mínima de Tração (Tabela 17.3)",
            "Taxa de armadura inferior abaixo do mínimo de 0,15% (até C30).",
            "Escolha 'Econômica (2 Ø 16 mm)' ou 'Reforçada (2 Ø 20 mm)'.",
        )
    } else if rule.contains("17.4.1") || rule.contains("18.3.3") {
        (
            "NBR 6118 17.4.1 / 18.3.3 — Armadura Transversal (Estribos)",
            "Espaçamento ou taxa mínima dos estribos fora do limite normativo para cisalhamento.",
            "Ajuste o diâmetro (≥ 5 mm) ou reduza o espaçamento dos estribos na aba Vigas/Pilares.",
        )
    } else if rule.contains("18.4.2.2") {
        (
            "NBR 6118 18.4.2.2 — Espaçamento Máximo em Pilares (≤ 300 mm)",
            "A distância entre barras longitudinais na maior face do pilar ultrapassou 300 mm (ex.: 308 mm em face de 400 mm).",
            "Deixe marcado 'Pilares: barra intermediária na face > 350 mm' para usar 3 barras com estribo suplementar.",
        )
    } else if rule.contains("18.4.2.1") {
        (
            "NBR 6118 18.4.2.1 — Bitola Mínima em Pilares (≥ 10 mm)",
            "Armadura longitudinal de pilares deve ter diâmetro mínimo de 10 mm e taxa mínima de 0,40%.",
            "Use bitola ≥ 12 mm ou aumente a bitola/quantidade de barras na aba Pilares.",
        )
    } else if rule.contains("18.3.2") {
        (
            "NBR 6118 18.3.2 — Espaçamento Livre Mínimo entre Barras",
            "Espaçamento livre horizontal/vertical insuficiente para passagem do vibrador e agregado graúdo.",
            "Reduza o número de barras na camada ou use bitola maior com menos barras (ex.: 2 Ø 16 mm).",
        )
    } else if rule.contains("19.3.3") {
        (
            "NBR 6118 19.3.3 — Armadura Mínima e Espaçamento em Lajes",
            "Espaçamento máximo entre barras da malha (> 200 mm ou 2h) ou taxa mínima não atendida.",
            "Reduza o espaçamento da malha na aba Lajes (ex.: c/ 150 mm).",
        )
    } else if rule.contains("7.4.7.2") {
        (
            "NBR 6118 7.4.7.2 — Cobrimento Nominal Mínimo (Tabela 7.2)",
            "Cobrimento adotado menor que o exigido pela Tabela 7.2 para esta CAA.",
            "Deixe 'Ajustar cobrimento mínimo pela CAA' marcado.",
        )
    } else {
        (
            "NBR 6118 — Verificação Normativa",
            "Parâmetro de armação ou espaçamento fora da faixa recomendada.",
            "Ajuste a bitola ou o espaçamento e aplique novamente.",
        )
    }
}

fn min_cover_nbr(category: &str, caa: i64) -> f64 {
    match (category, caa.clamp(1, 4)) {
        ("floor", 1) => 20.0, ("floor", 2) => 25.0, ("floor", 3) => 35.0, ("floor", _) => 45.0,
        ("footing", _) => 50.0,
        (_, 1) => 25.0, (_, 2) => 30.0, (_, 3) => 40.0, (_, _) => 50.0,
    }
}

fn cat_pt(cat: &str) -> &'static str {
    match cat {
        "beam" => "Viga",
        "column" | "structural_column" => "Pilar",
        "floor" => "Laje",
        "footing" => "Sapata",
        _ => "Elemento",
    }
}

// ─── helpers visuais (tema claro estilo CAD Windows) ─────────────────────────

fn apply_cad_light_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::light();
    visuals.window_fill = Color32::from_rgb(240, 240, 240);
    visuals.panel_fill = Color32::from_rgb(240, 240, 240);
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(200, 200, 205));
    visuals.window_rounding = Rounding::same(4.0);
    ctx.set_visuals(visuals);
}

fn tab_btn(ui: &mut egui::Ui, current: &mut Tab, target: Tab, label: &str) {
    let active = std::mem::discriminant(current) == std::mem::discriminant(&target);
    let btn = egui::SelectableLabel::new(active, RichText::new(label).strong());
    if ui.add(btn).clicked() {
        *current = target;
    }
}

fn group_box(ui: &mut egui::Ui, title: &str, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::group(ui.style())
        .fill(Color32::WHITE)
        .stroke(Stroke::new(1.0, Color32::from_rgb(205, 210, 218)))
        .rounding(Rounding::same(3.0))
        .inner_margin(egui::Margin::same(10.0))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(RichText::new(title).strong().color(Color32::from_rgb(30, 58, 138)));
            ui.add_space(4.0);
            add_contents(ui);
        });
}

fn diam_combo(ui: &mut egui::Ui, id: &str, val: &mut f64, options: &[f64]) {
    egui::ComboBox::from_id_salt(id)
        .width(78.0)
        .selected_text(format!("Ø {:.1} mm", *val))
        .show_ui(ui, |ui| {
            for &d in options {
                ui.selectable_value(val, d, format!("Ø {d:.1} mm"));
            }
        });
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size(Vec2::new(860.0, 620.0))
            .with_min_inner_size(Vec2::new(720.0, 500.0))
            .with_title("MA-Rebars 2026 — Detalhamento Estrutural"),
        ..Default::default()
    };
    eframe::run_native(
        "MA-Rebars 2026",
        options,
        Box::new(|cc| Ok(Box::new(MaRebarsApp::new(cc)))),
    )
}
