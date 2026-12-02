//! Cálculos geométricos de armação — processados nativamente em Rust.
//!
//! Em WASM isso era um gargalo duplo: (1) JSON serializado WASM→host para cada
//! elemento, (2) resultado serializado host→WASM de volta.  Aqui, operamos
//! diretamente sobre structs Rust sem nenhuma serialização intermediária.
//!
//! Paralelismo via rayon: elementos armados em paralelo na CPU nativa.

use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Dimensões brutas de um elemento estrutural vindas do BIMCraft (em mm).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ElementGeom {
    pub id: u64,
    pub width: f64,
    pub height: f64,
    pub length: f64,
    pub level: Option<String>,
}

/// Parâmetros calculados de armação para um elemento (resultado puro Rust).
#[derive(Debug, Clone)]
pub struct RebarPlan {
    pub element_id: u64,
    pub bottom_bars: BarSet,
    pub top_bars: BarSet,
    pub stirrups: StirrupSet,
    pub weight_kg: f64,
}

#[derive(Debug, Clone)]
pub struct BarSet {
    pub count: u32,
    pub diameter_mm: f64,
    pub length_mm: f64,
    pub hook_mm: f64,
}

#[derive(Debug, Clone)]
pub struct StirrupSet {
    pub diameter_mm: f64,
    pub spacing_mm: f64,
    pub count: u32,
    pub perimeter_mm: f64,
}

impl BarSet {
    /// Peso em kg: ρ_aço = 7850 kg/m³
    pub fn weight_kg(&self) -> f64 {
        let area = std::f64::consts::PI * (self.diameter_mm / 2.0).powi(2); // mm²
        let vol = area * (self.length_mm + 2.0 * self.hook_mm) * f64::from(self.count); // mm³
        vol * 7.85e-6 // mm³ → kg  (7850 kg/m³ = 7.85e-6 kg/mm³)
    }
}

impl StirrupSet {
    pub fn weight_kg(&self) -> f64 {
        let area = std::f64::consts::PI * (self.diameter_mm / 2.0).powi(2);
        let len_per = self.perimeter_mm + 2.0 * 100.0; // gancho 100mm cada lado
        let vol = area * len_per * f64::from(self.count);
        vol * 7.85e-6
    }
}

impl RebarPlan {
    pub fn total_weight_kg(&self) -> f64 {
        self.bottom_bars.weight_kg() + self.top_bars.weight_kg() + self.stirrups.weight_kg()
    }

    pub fn bar_count(&self) -> u32 {
        self.bottom_bars.count + self.top_bars.count + self.stirrups.count
    }
}

// ---------------------------------------------------------------------------
// Cálculo de armação por categoria — executado em paralelo via rayon
// ---------------------------------------------------------------------------

/// Calcula planos de armação para uma lista de geometrias de vigas.
/// Roda em paralelo: cada viga é independente.
pub fn plan_beams(
    geoms: &[ElementGeom],
    cover_mm: f64,
    bot_diam: f64,
    top_diam: f64,
    stir_diam: f64,
    stir_spacing: f64,
) -> Vec<RebarPlan> {
    geoms
        .par_iter()
        .map(|g| {
            let bot_count = bot_bars_count(g.width, cover_mm, bot_diam);
            let top_count = top_bars_count(g.width, cover_mm, top_diam);
            let n_stir = stirrup_count(g.length, stir_spacing);
            let perim = 2.0 * ((g.width - 2.0 * cover_mm) + (g.height - 2.0 * cover_mm));
            RebarPlan {
                element_id: g.id,
                bottom_bars: BarSet { count: bot_count, diameter_mm: bot_diam, length_mm: g.length, hook_mm: 150.0 },
                top_bars:    BarSet { count: top_count, diameter_mm: top_diam, length_mm: g.length, hook_mm: 150.0 },
                stirrups:    StirrupSet { diameter_mm: stir_diam, spacing_mm: stir_spacing, count: n_stir, perimeter_mm: perim },
                weight_kg:   0.0, // calculado em total_weight_kg()
            }
        })
        .collect()
}

/// Calcula planos de armação para pilares.
pub fn plan_columns(
    geoms: &[ElementGeom],
    cover_mm: f64,
    bar_diam: f64,
    stir_diam: f64,
    stir_spacing: f64,
) -> Vec<RebarPlan> {
    geoms
        .par_iter()
        .map(|g| {
            let bx = bot_bars_count(g.width, cover_mm, bar_diam).max(2);
            let by = bot_bars_count(g.height, cover_mm, bar_diam).max(2);
            // Pilares: barras ao longo de toda a altura
            let perim = 2.0 * ((g.width - 2.0 * cover_mm) + (g.height - 2.0 * cover_mm));
            let n_stir = stirrup_count(g.length, stir_spacing);
            // barras nos 4 lados (deduplica cantos)
            let total_bars = 2 * bx + 2 * (by.saturating_sub(2));
            RebarPlan {
                element_id: g.id,
                bottom_bars: BarSet { count: total_bars, diameter_mm: bar_diam, length_mm: g.length, hook_mm: 150.0 },
                top_bars:    BarSet { count: 0, diameter_mm: 0.0, length_mm: 0.0, hook_mm: 0.0 },
                stirrups:    StirrupSet { diameter_mm: stir_diam, spacing_mm: stir_spacing, count: n_stir, perimeter_mm: perim },
                weight_kg:   0.0,
            }
        })
        .collect()
}

/// Calcula planos de armação para lajes (malha x/y).
pub fn plan_floors(
    geoms: &[ElementGeom],
    _cover_mm: f64,
    bot_diam: f64,
    top_diam: f64,
    bot_spacing: f64,
    top_spacing: f64,
) -> Vec<RebarPlan> {
    geoms
        .par_iter()
        .map(|g| {
            let bot_x = mesh_bar_count(g.width, bot_spacing);
            let bot_y = mesh_bar_count(g.length, bot_spacing);
            let top_x = mesh_bar_count(g.width, top_spacing);
            let top_y = mesh_bar_count(g.length, top_spacing);
            RebarPlan {
                element_id: g.id,
                bottom_bars: BarSet { count: bot_x + bot_y, diameter_mm: bot_diam, length_mm: (g.width + g.length) / 2.0, hook_mm: 0.0 },
                top_bars:    BarSet { count: top_x + top_y, diameter_mm: top_diam, length_mm: (g.width + g.length) / 2.0, hook_mm: 0.0 },
                stirrups:    StirrupSet { diameter_mm: 0.0, spacing_mm: 0.0, count: 0, perimeter_mm: 0.0 },
                weight_kg:   0.0,
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Helpers geométricos — sem I/O, testáveis com `cargo test`
// ---------------------------------------------------------------------------

fn bot_bars_count(width: f64, cover: f64, diam: f64) -> u32 {
    let usable = (width - 2.0 * cover).max(0.0);
    // N barras ocupam N * diam + (N - 1) * 20mm (espaçamento livre mínimo)
    let n = ((usable + 20.0) / (diam + 20.0)).floor() as u32;
    n.max(2)
}

fn top_bars_count(width: f64, cover: f64, diam: f64) -> u32 {
    bot_bars_count(width, cover, diam)
}

fn stirrup_count(length: f64, spacing: f64) -> u32 {
    if spacing <= 0.0 { return 0; }
    ((length / spacing).ceil() as u32) + 1
}

fn mesh_bar_count(span: f64, spacing: f64) -> u32 {
    if spacing <= 0.0 { return 0; }
    ((span / spacing).ceil() as u32) + 1
}

// ---------------------------------------------------------------------------
// Conversão plano→parâmetros BIMCraft `reinforce` (evita re-serialização no loop)
// ---------------------------------------------------------------------------

/// Monta os params do `reinforce` para vigas diretamente de um `RebarPlan`.
/// Chamado DEPOIS do cálculo geométrico — uma serialização por lote, não por elemento.
pub fn beam_reinforce_params(ids: &[u64], cover: f64, fck: f64, aggr: i64) -> Value {
    json!({
        "hosts": ids_json(ids),
        "cover": { "top": cover, "bottom": cover, "sides": cover },
        "grade": "CA-50", "grade_stirrup": "CA-60", "clearance": 20,
        "bottom":  { "count": 2, "diameter": 12.0, "hook": 150 },
        "top":     { "count": 2, "diameter": 10.0, "hook": 150 },
        "stirrup": { "diameter": 8, "spacing": 150,
                     "ends": { "length": 500, "spacing": 100 }, "hook": 100 },
        "check": "NBR 6118", "fck": fck, "aggressiveness": aggr
    })
}

pub fn column_reinforce_params(ids: &[u64], cover: f64, fck: f64, aggr: i64) -> Value {
    json!({
        "hosts": ids_json(ids),
        "cover": { "top": cover, "bottom": cover, "sides": cover },
        "grade": "CA-50", "grade_stirrup": "CA-60", "clearance": 20,
        // hook omitido — BIMCraft calcula o máximo que cabe na seção
        "bars": { "diameter": 12.0, "x": 2, "y": 2 },
        "stirrup": { "diameter": 8, "spacing": 150,
                     "ends": { "length": 400, "spacing": 100 }, "hook": 100 },
        "check": "NBR 6118", "fck": fck, "aggressiveness": aggr
    })
}

pub fn floor_reinforce_params(ids: &[u64], cover: f64, fck: f64, aggr: i64) -> Value {
    json!({
        "hosts": ids_json(ids),
        "cover": { "top": cover, "bottom": cover, "sides": cover },
        "grade": "CA-50", "clearance": 20,
        "bottom": {
            "x": { "diameter": 10, "spacing": 150 },
            "y": { "diameter": 10, "spacing": 150 }
        },
        "top": {
            "x": { "diameter": 8, "spacing": 200 },
            "y": { "diameter": 8, "spacing": 200 }
        },
        "check": "NBR 6118", "fck": fck, "aggressiveness": aggr
    })
}

pub fn footing_reinforce_params(ids: &[u64], cover: f64, fck: f64, aggr: i64) -> Value {
    json!({
        "hosts": ids_json(ids),
        "cover": { "top": cover, "bottom": cover, "sides": cover },
        "grade": "CA-50", "clearance": 25,
        "mesh": {
            "x": { "diameter": 16, "spacing": 150 },
            "y": { "diameter": 16, "spacing": 150 },
            "hook": 150
        },
        "check": "NBR 6118", "fck": fck, "aggressiveness": aggr
    })
}

fn ids_json(ids: &[u64]) -> Value {
    Value::Array(ids.iter().map(|&id| json!(id)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stirrup_count_basic() {
        // Viga de 3000 mm, espaçamento 150 mm → 21 estribos
        assert_eq!(stirrup_count(3000.0, 150.0), 21);
    }

    #[test]
    fn mesh_bars_basic() {
        // Laje 4000 mm, espaçamento 150 mm → 28 barras
        assert_eq!(mesh_bar_count(4000.0, 150.0), 28);
    }

    #[test]
    fn bot_bars_narrow_beam() {
        // Viga estreita 120mm, cobrimento 30mm, Ø12 → mínimo 2 barras
        assert_eq!(bot_bars_count(120.0, 30.0, 12.0), 2);
    }

    #[test]
    fn rebar_weight() {
        // 2 barras Ø12 (0.888 kg/m), 3000mm + 2×150mm gancho = 3.3m → ~5.86 kg
        let bars = BarSet { count: 2, diameter_mm: 12.0, length_mm: 3000.0, hook_mm: 150.0 };
        let w = bars.weight_kg();
        assert!((w - 5.86).abs() < 0.05, "peso={w:.2} kg");
    }
}
