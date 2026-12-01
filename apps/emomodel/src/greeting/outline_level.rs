pub(super) use procedural_hair::contour::{MAX_LEVEL, MIN_LEVEL};

pub(super) const OFF_LEVEL: u8 = 0;

#[derive(Clone, Copy)]
pub(super) enum Scene {
    Normal,
    Saiyajin,
    Butterfly,
}

impl Scene {
    pub(super) fn active(saiyajin: bool, butterfly: bool) -> Self {
        match (saiyajin, butterfly) {
            (true, _) => Self::Saiyajin,
            (false, true) => Self::Butterfly,
            (false, false) => Self::Normal,
        }
    }
}

pub(super) struct OutlineLevels {
    levels: [u8; 3],
    enabled: bool,
}

impl Default for OutlineLevels {
    fn default() -> Self {
        Self {
            levels: [MIN_LEVEL, MAX_LEVEL, 4],
            enabled: true,
        }
    }
}

impl OutlineLevels {
    pub(super) fn level(&self, scene: Scene) -> u8 {
        if self.enabled {
            self.levels[scene as usize]
        } else {
            OFF_LEVEL
        }
    }

    pub(super) fn select(&mut self, scene: Scene, level: u8) {
        self.enabled = level != OFF_LEVEL;
        if self.enabled {
            self.levels[scene as usize] = level.clamp(MIN_LEVEL, MAX_LEVEL);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outline_levels_keep_each_scenes_manual_selection() {
        let mut levels = OutlineLevels::default();
        let normal = Scene::active(false, false);
        let butterfly = Scene::active(false, true);
        let saiyajin = Scene::active(true, true);

        assert_eq!(levels.level(normal), 2);
        assert_eq!(levels.level(butterfly), 4);
        assert_eq!(levels.level(saiyajin), 5);

        levels.select(normal, 3);
        levels.select(butterfly, 5);
        levels.select(saiyajin, 2);

        assert_eq!(levels.level(Scene::active(false, false)), 3);
        assert_eq!(levels.level(Scene::active(false, true)), 5);
        assert_eq!(levels.level(Scene::active(true, false)), 2);
    }

    #[test]
    fn off_applies_across_scenes_until_a_level_is_selected() {
        let mut levels = OutlineLevels::default();
        levels.select(Scene::Normal, 3);
        levels.select(Scene::Normal, OFF_LEVEL);

        for scene in [Scene::Normal, Scene::Saiyajin, Scene::Butterfly] {
            assert_eq!(levels.level(scene), OFF_LEVEL);
        }

        levels.select(Scene::Butterfly, 2);
        assert_eq!(levels.level(Scene::Normal), 3);
        assert_eq!(levels.level(Scene::Saiyajin), 5);
        assert_eq!(levels.level(Scene::Butterfly), 2);
    }
}
