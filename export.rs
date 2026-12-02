//! Export nativo de quadro de armação para XLSX — organizado por categoria estrutural,
//! nível, elemento hospedeiro, camada, aço e bitola.

use anyhow::Result;
use rust_xlsxwriter::{Color, Format, FormatAlign, Workbook};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use crate::bim::BimSession;

#[derive(Clone)]
struct HostInfo {
    id: u64,
    cat_order: u8,
    cat_label: &'static str,
    elem_type: String,
    level_name: String,
    level_elev: i64,
}

#[derive(Default)]
struct AggRow {
    count: u64,
    total_len_mm: f64,
    total_weight_kg: f64,
}

/// Busca níveis, elementos estruturais e todas as barras no BIMCraft e gera
/// um XLSX completo com 3 abas: Resumo, Quadro Agrupado e Detalhado por Elemento.
pub async fn export_project_xlsx(sess: &BimSession, path: &Path) -> Result<(u64, f64)> {
    // 1. Mapa de níveis (guid -> (nome, elevação_mm))
    let levels = sess.fetch_elements("level", None, 500).await.unwrap_or_default();
    let mut level_map: HashMap<String, (String, i64)> = HashMap::new();
    for lvl in &levels {
        if let Some(guid) = lvl["guid"].as_str() {
            let name = lvl["name"].as_str().unwrap_or("Sem Nível").to_string();
            let elev = lvl["elevation"].as_f64().unwrap_or(0.0).round() as i64;
            level_map.insert(guid.to_string(), (name, elev));
        }
    }

    // 2. Mapa de elementos estruturais em ordem construtiva (Fundação -> Pilares -> Vigas -> Lajes)
    let mut host_map: HashMap<String, HostInfo> = HashMap::new();
    let cats = [
        ("footing",           1u8, "1. Fundação (Sapatas)"),
        ("structural_column", 2u8, "2. Pilares"),
        ("column",            2u8, "2. Pilares"),
        ("beam",              3u8, "3. Vigas"),
        ("floor",             4u8, "4. Lajes"),
    ];

    for (cat, order, label) in cats {
        let elems = sess.fetch_elements(cat, None, 10_000).await.unwrap_or_default();
        for el in elems {
            let Some(guid) = el["guid"].as_str() else { continue };
            let id = el["id"].as_u64().unwrap_or(0);
            let etype = el["type"].as_str().unwrap_or("-").to_string();
            let lguid = el["level"].as_str().unwrap_or("");
            let (lname, lelev) = level_map
                .get(lguid)
                .cloned()
                .unwrap_or_else(|| ("Sem Nível".to_string(), 0));
            host_map.insert(guid.to_string(), HostInfo {
                id,
                cat_order: order,
                cat_label: label,
                elem_type: etype,
                level_name: lname,
                level_elev: lelev,
            });
        }
    }

    // 3. Busca todas as barras (rebar) — sem limite de 10k se houver mais
    let rebars = sess.fetch_elements("rebar", None, 100_000).await?;

    // Agregações
    // (cat_order, cat_label) -> (hosts_set, AggRow)
    let mut by_cat: BTreeMap<(u8, &'static str), (std::collections::BTreeSet<u64>, AggRow)> = BTreeMap::new();

    // (cat_order, cat_label, level_elev, level_name, grade, layer_pt, diam_x10, len_mm_round) -> AggRow
    let mut by_group: BTreeMap<(u8, &'static str, i64, String, String, String, i64, i64), AggRow> = BTreeMap::new();

    // (cat_order, cat_label, level_elev, level_name, host_id, elem_type, layer_pt, grade, diam_x10, len_mm_round) -> AggRow
    let mut by_elem: BTreeMap<(u8, &'static str, i64, String, u64, String, String, String, i64, i64), AggRow> = BTreeMap::new();

    let mut total_bars = 0u64;
    let mut total_weight = 0.0f64;

    for r in &rebars {
        let diam = r["diameter"].as_f64().unwrap_or(0.0);
        let len = r["length"].as_f64().unwrap_or(0.0);
        let w = r["weight_kg"].as_f64().unwrap_or(0.0);
        let grade = r["grade"].as_str().unwrap_or("CA-50").to_string();
        let layer_pt = layer_label(r["layer"].as_str().unwrap_or("bars")).to_string();
        let host_guid = r["host"].as_str().unwrap_or("");
        let bar_lguid = r["level"].as_str().unwrap_or("");

        let host = host_map.get(host_guid).cloned().unwrap_or_else(|| {
            let (lname, lelev) = level_map
                .get(bar_lguid)
                .cloned()
                .unwrap_or_else(|| ("Sem Nível".to_string(), 0));
            HostInfo {
                id: r["id"].as_u64().unwrap_or(0),
                cat_order: 9,
                cat_label: "9. Outros",
                elem_type: "-".to_string(),
                level_name: lname,
                level_elev: lelev,
            }
        });

        total_bars += 1;
        total_weight += w;

        let diam_k = (diam * 10.0).round() as i64;
        let len_k = len.round() as i64;

        let cat_entry = by_cat.entry((host.cat_order, host.cat_label)).or_default();
        cat_entry.0.insert(host.id);
        cat_entry.1.count += 1;
        cat_entry.1.total_len_mm += len;
        cat_entry.1.total_weight_kg += w;

        let grp_entry = by_group
            .entry((host.cat_order, host.cat_label, host.level_elev, host.level_name.clone(), grade.clone(), layer_pt.clone(), diam_k, len_k))
            .or_default();
        grp_entry.count += 1;
        grp_entry.total_len_mm += len;
        grp_entry.total_weight_kg += w;

        let el_entry = by_elem
            .entry((host.cat_order, host.cat_label, host.level_elev, host.level_name, host.id, host.elem_type, layer_pt, grade, diam_k, len_k))
            .or_default();
        el_entry.count += 1;
        el_entry.total_len_mm += len;
        el_entry.total_weight_kg += w;
    }

    // 4. Monta Workbook com 3 abas formatadas
    let mut wb = Workbook::new();

    let hdr = Format::new()
        .set_bold()
        .set_background_color(Color::RGB(0x1E3A8A))
        .set_font_color(Color::White)
        .set_align(FormatAlign::Center);
    let tot_fmt = Format::new()
        .set_bold()
        .set_background_color(Color::RGB(0xE5E7EB))
        .set_num_format("0.00");
    let tot_int = Format::new()
        .set_bold()
        .set_background_color(Color::RGB(0xE5E7EB))
        .set_num_format("#,##0");
    let tot_lbl = Format::new()
        .set_bold()
        .set_background_color(Color::RGB(0xE5E7EB));
    let num2 = Format::new().set_num_format("0.00");
    let num1 = Format::new().set_num_format("0.0");
    let int_fmt = Format::new().set_num_format("#,##0");

    // ── Aba 1: Resumo por Categoria ──
    {
        let ws = wb.add_worksheet();
        ws.set_name("Resumo por Categoria")?;
        let headers = ["Categoria Estrutural", "Elementos Armados", "Qtd. Barras", "Comprimento Total (m)", "Peso Total (kg)", "% do Peso"];
        for (c, h) in headers.iter().enumerate() {
            ws.write_with_format(0, c as u16, *h, &hdr)?;
        }

        let mut r_idx = 1u32;
        let mut sum_elems = 0usize;
        let mut sum_len_m = 0.0f64;

        for ((_, cat_lbl), (hosts_set, agg)) in &by_cat {
            let len_m = agg.total_len_mm / 1000.0;
            let pct = if total_weight > 0.0 { agg.total_weight_kg / total_weight * 100.0 } else { 0.0 };
            ws.write(r_idx, 0, *cat_lbl)?;
            ws.write_with_format(r_idx, 1, hosts_set.len() as f64, &int_fmt)?;
            ws.write_with_format(r_idx, 2, agg.count as f64, &int_fmt)?;
            ws.write_with_format(r_idx, 3, len_m, &num2)?;
            ws.write_with_format(r_idx, 4, agg.total_weight_kg, &num2)?;
            ws.write_with_format(r_idx, 5, pct, &num1)?;
            sum_elems += hosts_set.len();
            sum_len_m += len_m;
            r_idx += 1;
        }

        ws.write_with_format(r_idx, 0, "TOTAL GERAL", &tot_lbl)?;
        ws.write_with_format(r_idx, 1, sum_elems as f64, &tot_int)?;
        ws.write_with_format(r_idx, 2, total_bars as f64, &tot_int)?;
        ws.write_with_format(r_idx, 3, sum_len_m, &tot_fmt)?;
        ws.write_with_format(r_idx, 4, total_weight, &tot_fmt)?;
        ws.write_with_format(r_idx, 5, if total_weight > 0.0 { 100.0 } else { 0.0 }, &tot_fmt)?;
        ws.autofit();
    }

    // ── Aba 2: Quadro Agrupado ──
    {
        let ws = wb.add_worksheet();
        ws.set_name("Quadro de Aço Agrupado")?;
        let headers = ["Categoria", "Nível", "Aço", "Camada", "Ø (mm)", "Qtd. Barras", "Comp. Unit. (mm)", "Comp. Total (m)", "Peso Total (kg)"];
        for (c, h) in headers.iter().enumerate() {
            ws.write_with_format(0, c as u16, *h, &hdr)?;
        }

        let mut r_idx = 1u32;
        for ((_, cat_lbl, _, lvl_name, grade, layer, diam_k, len_k), agg) in &by_group {
            ws.write(r_idx, 0, *cat_lbl)?;
            ws.write(r_idx, 1, lvl_name.as_str())?;
            ws.write(r_idx, 2, grade.as_str())?;
            ws.write(r_idx, 3, layer.as_str())?;
            ws.write_with_format(r_idx, 4, (*diam_k as f64) / 10.0, &num1)?;
            ws.write_with_format(r_idx, 5, agg.count as f64, &int_fmt)?;
            ws.write_with_format(r_idx, 6, *len_k as f64, &int_fmt)?;
            ws.write_with_format(r_idx, 7, agg.total_len_mm / 1000.0, &num2)?;
            ws.write_with_format(r_idx, 8, agg.total_weight_kg, &num2)?;
            r_idx += 1;
        }
        ws.autofit();
    }

    // ── Aba 3: Detalhado por Elemento ──
    {
        let ws = wb.add_worksheet();
        ws.set_name("Detalhado por Elemento")?;
        let headers = ["ID Elemento", "Categoria", "Tipo", "Nível", "Camada", "Aço", "Ø (mm)", "Qtd. Barras", "Comp. Unit. (mm)", "Peso Total (kg)"];
        for (c, h) in headers.iter().enumerate() {
            ws.write_with_format(0, c as u16, *h, &hdr)?;
        }

        let mut r_idx = 1u32;
        for ((_, cat_lbl, _, lvl_name, host_id, etype, layer, grade, diam_k, len_k), agg) in &by_elem {
            ws.write_with_format(r_idx, 0, *host_id as f64, &int_fmt)?;
            ws.write(r_idx, 1, *cat_lbl)?;
            ws.write(r_idx, 2, etype.as_str())?;
            ws.write(r_idx, 3, lvl_name.as_str())?;
            ws.write(r_idx, 4, layer.as_str())?;
            ws.write(r_idx, 5, grade.as_str())?;
            ws.write_with_format(r_idx, 6, (*diam_k as f64) / 10.0, &num1)?;
            ws.write_with_format(r_idx, 7, agg.count as f64, &int_fmt)?;
            ws.write_with_format(r_idx, 8, *len_k as f64, &int_fmt)?;
            ws.write_with_format(r_idx, 9, agg.total_weight_kg, &num2)?;
            r_idx += 1;
        }
        ws.autofit();
    }

    wb.save(path)?;
    tracing::info!("XLSX estruturado exportado: {} ({total_bars} barras, {total_weight:.2} kg)", path.display());
    Ok((total_bars, total_weight))
}

fn layer_label(raw: &str) -> &'static str {
    match raw {
        "bottom" => "Inferior",
        "top"    => "Superior",
        "stirrup" | "stirrups" => "Estribo",
        "skin"   => "Pele",
        "ties"   => "Grampo",
        "mesh"   => "Malha",
        "bars"   => "Longitudinal",
        _        => "Geral",
    }
}

/// Exporta sumário de notas NBR para CSV (formato leve para integração com outros sistemas).
#[allow(dead_code)]
pub fn export_nbr_csv(notes: &[String], path: &Path) -> Result<()> {
    use std::io::Write;
    let mut f = std::fs::File::create(path)?;
    writeln!(f, "Regra,Descrição")?;
    for note in notes {
        let s = note.trim_start_matches("- ");
        let (rule, desc) = s.split_once(':').unwrap_or((s, ""));
        writeln!(f, "\"{}\",\"{}\"", rule.trim(), desc.trim().replace('"', "\"\""))?;
    }
    tracing::info!("CSV NBR exportado: {}", path.display());
    Ok(())
}
