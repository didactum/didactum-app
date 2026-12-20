//! 2D molecular structure and chemical reaction depiction via `chematic` & `chematic-depict`.

use serde::{Deserialize, Serialize};

use crate::{parse_svg_dimensions, RenderError, RenderResult};

/// Explicit provenance note attached to all 2D molecular and reaction depictions.
pub const DEPICTION_2D_ONLY_NOTE: &str =
    "2D topological/skeletal depiction only; bond angles and coordinates are schematic and do not represent a 3D conformer.";

/// Rendered 2D CPK-colored molecule SVG with chemical metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MoleculeAsset {
    pub svg: String,
    pub width: f64,
    pub height: f64,
    pub smiles: String,
    pub formula: String,
    pub molecular_weight: f64,
    pub logp: f64,
    pub atom_count: usize,
    pub bond_count: usize,
    /// Always `true`: confirms depiction is 2D schematic only (never a 3D conformer).
    pub depiction_is_2d_only: bool,
    pub depiction_note: String,
}

/// Rendered 2D chemical reaction SVG with component counts.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReactionAsset {
    pub svg: String,
    pub width: f64,
    pub height: f64,
    pub rxn_smiles: String,
    pub reactant_count: usize,
    pub agent_count: usize,
    pub product_count: usize,
    /// Always `true`: confirms depiction is 2D schematic only (never a 3D conformer).
    pub depiction_is_2d_only: bool,
    pub depiction_note: String,
}

/// Parse a SMILES string and render a CPK-colored 2D SVG alongside molecular formula and MW metadata.
pub fn render_smiles(smiles: &str) -> RenderResult<MoleculeAsset> {
    let trimmed = smiles.trim();
    if trimmed.is_empty() {
        return Err(RenderError::InvalidInput(
            "SMILES string must not be empty".to_string(),
        ));
    }

    let mol = chematic::smiles::parse(trimmed)
        .map_err(|e| RenderError::Chem(format!("SMILES parse failed for '{trimmed}': {e}")))?;

    let formula = chematic::chem::calc_mol_formula(&mol);
    let molecular_weight = chematic::chem::molecular_weight(&mol);
    let logp = chematic::chem::logp_crippen(&mol);
    let atom_count = mol.atom_count();
    let bond_count = mol.bond_count();
    let svg = chematic_depict::depict_svg(&mol);
    let (width, height, _) = parse_svg_dimensions(&svg);

    Ok(MoleculeAsset {
        svg,
        width,
        height,
        smiles: trimmed.to_string(),
        formula,
        molecular_weight,
        logp,
        atom_count,
        bond_count,
        depiction_is_2d_only: true,
        depiction_note: DEPICTION_2D_ONLY_NOTE.to_string(),
    })
}

/// Parse a reaction SMILES string (`reactants>agents>products`) and render a 2D reaction SVG.
pub fn render_reaction(rxn_smiles: &str) -> RenderResult<ReactionAsset> {
    let trimmed = rxn_smiles.trim();
    if trimmed.is_empty() {
        return Err(RenderError::InvalidInput(
            "Reaction SMILES string must not be empty".to_string(),
        ));
    }

    let rxn = chematic::rxn::parse_reaction(trimmed).map_err(|e| {
        RenderError::Chem(format!("reaction SMILES parse failed for '{trimmed}': {e}"))
    })?;

    let reactant_count = rxn.reactants.len();
    let agent_count = rxn.agents.len();
    let product_count = rxn.products.len();
    let svg = chematic_depict::depict_reaction_svg(&rxn);
    let (width, height, _) = parse_svg_dimensions(&svg);

    Ok(ReactionAsset {
        svg,
        width,
        height,
        rxn_smiles: trimmed.to_string(),
        reactant_count,
        agent_count,
        product_count,
        depiction_is_2d_only: true,
        depiction_note: DEPICTION_2D_ONLY_NOTE.to_string(),
    })
}
