pub(super) use procedural_hair::contour::{MAX_LEVEL, MIN_LEVEL, next_level as next};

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

pub(super) struct OutlineLevels([u8; 3]);

impl Default for OutlineLevels {
    fn default() -> Self {
        Self([MIN_LEVEL, MAX_LEVEL, MAX_LEVEL])
    }
}

impl OutlineLevels {
    pub(super) fn level(&self, scene: Scene) -> u8 {
        self.0[scene as usize]
    }

    pub(super) fn select(&mut self, scene: Scene, level: u8) {
        self.0[scene as usize] = level.clamp(MIN_LEVEL, MAX_LEVEL);
    }

    pub(super) fn cycle(&mut self, scene: Scene) {
        self.select(scene, next(self.level(scene)));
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
        assert_eq!(levels.level(butterfly), 5);
        assert_eq!(levels.level(saiyajin), 5);

        levels.cycle(normal);
        levels.select(butterfly, 4);
        levels.cycle(saiyajin);

        assert_eq!(levels.level(Scene::active(false, false)), 3);
        assert_eq!(levels.level(Scene::active(false, true)), 4);
        assert_eq!(levels.level(Scene::active(true, false)), 2);
    }
}
