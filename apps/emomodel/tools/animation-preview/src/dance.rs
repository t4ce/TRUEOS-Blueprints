use std::{fs, path::Path};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use crate::HUMANOID_GLB;

pub(super) fn load(path: &Path) -> Result<(Value, Value)> {
    let avatar = gltf::Gltf::from_slice(HUMANOID_GLB)?;
    let blob = avatar.blob.as_deref().context("missing avatar buffer")?;
    let skin = avatar.skins().next().context("missing avatar skin")?;
    let joint_nodes: Vec<_> = skin.joints().map(|joint| joint.index()).collect();
    let inverse_binds: Vec<_> = skin
        .reader(|_| Some(blob))
        .read_inverse_bind_matrices()
        .context("missing avatar inverse bind matrices")?
        .collect();
    ensure!(
        joint_nodes.len() == inverse_binds.len(),
        "avatar skin size changed"
    );

    let node_index = |name: &str| -> Result<usize> {
        avatar
            .nodes()
            .find(|node| node.name() == Some(name))
            .map(|node| node.index())
            .with_context(|| format!("missing avatar joint {name}"))
    };
    let slot = |name| -> Result<usize> {
        let index = node_index(name)?;
        joint_nodes
            .iter()
            .position(|&joint| joint == index)
            .context("joint is outside the skin")
    };
    let hips = node_index("J_Bip_C_Hips")?;
    let legs = [
        [slot("J_Bip_L_UpperLeg")?, slot("J_Bip_L_LowerLeg")?],
        [slot("J_Bip_R_UpperLeg")?, slot("J_Bip_R_LowerLeg")?],
    ];
    let mut parents = vec![None; avatar.nodes().len()];
    for node in avatar.nodes() {
        for child in node.children() {
            ensure!(
                node.index() < child.index(),
                "avatar rig is not parent-first"
            );
            parents[child.index()] = Some(node.index());
        }
    }
    let rest = avatar
        .nodes()
        .map(|node| {
            let (translation, rotation, scale) = node.transform().decomposed();
            json!([parents[node.index()], translation, rotation, scale])
        })
        .collect::<Vec<_>>();

    let data = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    let groups: Vec<Value> = serde_json::from_slice(&data)?;
    let mut clips = Vec::new();
    for group in groups {
        let title = group["title"]
            .as_str()
            .context("missing dance source title")?;
        let mapping = group["bones"]
            .as_array()
            .context("missing dance joint map")?
            .iter()
            .map(|name| node_index(name.as_str().context("invalid dance joint name")?))
            .collect::<Result<Vec<_>>>()?;
        ensure!(
            mapping.first() == Some(&hips),
            "dance track must start with the hips"
        );
        for clip in group["clips"].as_array().context("missing dance clips")? {
            let mut clip = clip.clone();
            clip["source"] = json!(title);
            clip["mapping"] = json!(mapping);
            clip["start"] = json!(0);
            clip["loop"] = json!(true);
            clip["phases"] = json!([[0, clip["title"]]]);
            clips.push(clip);
        }
    }
    ensure!(!clips.is_empty(), "dance track catalog is empty");
    Ok((
        json!(clips),
        json!({
            "hips": hips, "legs": legs, "rest": rest,
            "joints": joint_nodes, "inverseBinds": inverse_binds,
        }),
    ))
}
