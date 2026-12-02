//! Verificação NBR 6118 — roda 100% em Rust nativo, sem cruzar boundary WASM.
//!
//! Sem overhead de serialização: recebe structs Rust, devolve structs Rust.
//! Resultado agrupado por regra (igual ao plugin WASM, mas sem custo de string
//! round-trip).

use std::collections::BTreeMap;
use serde_json::Value;

/// Resultado de uma verificação NBR de um elemento.
#[derive(Debug, Clone)]
pub struct NbrNote {
    pub rule: &'static str,
    pub detail: String,
    pub element_id: u64,
}

impl NbrNote {
    fn new(rule: &'static str, detail: impl Into<String>, id: u64) -> Self {
        Self { rule, detail: detail.into(), element_id: id }
    }
}

/// Verifica cobrimento mínimo por CAA (Classe de Agressividade Ambiental) conforme
/// NBR 6118 Tabela 7.2.
pub fn min_cover_mm(aggressiveness: i64) -> f64 {
    match aggressiveness {
        1 => 20.0,
        2 => 25.0,
        3 => 35.0,
        _ => 45.0, // CAA 4
    }
}

/// Verifica cobrimento de um único elemento.
pub fn check_cover(id: u64, cover: f64, aggressiveness: i64, face: &str) -> Option<NbrNote> {
    let min = min_cover_mm(aggressiveness);
    if cover < min {
        Some(NbrNote::new(
            "NBR 6118 7.4.7.2",
            format!(
                "cobrimento {face} de {cover:.0} mm abaixo do mínimo {min:.0} mm (CAA {aggressiveness})"
            ),
            id,
        ))
    } else {
        None
    }
}

/// Verifica taxa de armação mínima de viga (NBR 6118 §17.3.5.2).
pub fn check_beam_min_steel(id: u64, bot_area_mm2: f64, section_area_mm2: f64, fck: f64) -> Option<NbrNote> {
    // ρ_min = 0.15% para fck ≤ 30 MPa  (Tabela 17.3)
    let rho_min = if fck <= 30.0 { 0.0015 } else { 0.0019 };
    let rho = bot_area_mm2 / section_area_mm2;
    if rho < rho_min {
        Some(NbrNote::new(
            "NBR 6118 17.3.5.2",
            format!(
                "taxa de armação inferior {rho:.4} < mínima {rho_min:.4} (fck={fck:.0} MPa)"
            ),
            id,
        ))
    } else {
        None
    }
}

/// Agrupa notas por regra e formata texto conciso para exibição.
/// Evita listas enormes elemento-a-elemento.
pub fn group_notes(notes: &[NbrNote]) -> Vec<String> {
    let mut grouped: BTreeMap<&str, Vec<u64>> = BTreeMap::new();
    for n in notes {
        grouped.entry(n.rule).or_default().push(n.element_id);
    }
    grouped
        .into_iter()
        .map(|(rule, ids)| {
            if ids.len() <= 5 {
                let list: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
                format!("- {rule}: {} elemento(s) ({})", ids.len(), list.join(", "))
            } else {
                let preview: Vec<String> = ids[..5].iter().map(|id| id.to_string()).collect();
                format!("- {rule}: {} elemento(s) ({}, ...)", ids.len(), preview.join(", "))
            }
        })
        .collect()
}

/// Extrai notas NBR de uma resposta `reinforce` do BIMCraft e as agrupa.
pub fn extract_and_group(res: &Value) -> Vec<String> {
    let notes: Vec<NbrNote> = res["notes"]
        .as_array()
        .unwrap_or(&vec![])
        .iter()
        .filter_map(|v| v.as_str())
        .map(|s| parse_note_string(s))
        .collect();
    group_notes(&notes)
}

fn parse_note_string(s: &str) -> NbrNote {
    // Formato BIMCraft: "NBR 6118 X.Y.Z: ... (for the element NNNNNN)"
    let (rule, rest) = s.split_once(':').unwrap_or(("NBR", s));
    let (detail, id) = if let Some(pos) = rest.rfind("(for the ") {
        let id_str = rest[pos + 9..].trim_end_matches(')').trim();
        let id = id_str.parse::<u64>().unwrap_or(0);
        (&rest[..pos], id)
    } else {
        (rest, 0)
    };
    NbrNote {
        rule: Box::leak(rule.trim().to_string().into_boxed_str()),
        detail: detail.trim().to_string(),
        element_id: id,
    }
}
