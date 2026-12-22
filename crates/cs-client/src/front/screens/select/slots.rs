//! The character select scene's slot models on the client's worker pool (ENG-041, ENG-042, GST-091): each used slot's
//! model is read and parsed as a `blocking` task (ENG-067) and built on the frame thread from memory once its reads
//! arrive, never waited for by the frame (ENG-070, ENG-071). A list's models are shown together, in one frame, once
//! every one is built with its textures and plug meshes finished: the character-select context waits for them, its
//! loading screen drawing until then ([`SlotModels::settled`], Q-2154), and a newer list while the scene shows keeps
//! the shown slots until then (Q-2161). A slot whose model fails shows nothing, with a warning (ENG-056).

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use cs_engine::{
    assets::Assets,
    front_scene::{SelectScene, SlotCatalog, SlotModel, SlotReads, StagedSlot},
    scene::character::OutfitReader,
    tasks::TaskClass,
};

use crate::items::preview::pool::{LoadLog, PoolLoad};

/// The slot models of one character list: the tables they are dressed from, read once on the pool, then each model's
/// read on the pool and its build on the frame thread, staged off the scene until all are built, then swapped in
/// together. A newer character list makes a new value, and dropping this one cancels its loads still pending and its
/// staged models, the scene keeping the slots it shows (ENG-046).
#[derive(Debug, Default)]
pub(crate) struct SlotModels {
    /// The threads its loads ran on, for the tests of ENG-041.
    pub(crate) log: LoadLog,
    /// The models whose reads have not started: they wait for the tables.
    waiting: Vec<SlotModel>,
    catalog: Option<Arc<SlotCatalog>>,
    catalog_load: Option<PoolLoad<SlotCatalog>>,
    /// Each slot's model loading on the pool, by scene slot.
    loads: BTreeMap<u8, PoolLoad<Option<SlotReads>>>,
    /// Each built model, by scene slot.
    built: BTreeMap<u8, Built>,
    /// The built models have been swapped into the scene.
    shown: bool,
    /// Slots whose model reads wait, once running, until their gate's sender drops, for the tests of ENG-067.
    #[cfg(all(test, feature = "gpu", feature = "dev"))]
    gates: BTreeMap<u8, Arc<std::sync::Mutex<std::sync::mpsc::Receiver<()>>>>,
}

/// A built slot model: its reads, the pieces that failed so far, and the model staged until the swap; `streaming`
/// while some of its textures or plug meshes have not finished.
#[derive(Debug)]
struct Built {
    reads: SlotReads,
    failed: BTreeSet<String>,
    staged: Option<StagedSlot>,
    streaming: bool,
}

impl SlotModels {
    /// Queues the reads of `models` ([`SelectScene::slot_models`]), the slot models of a scene just loaded without
    /// them or of a newer list for the scene shown, on `assets`' worker pool: first the tables, then each model.
    pub(crate) fn start(assets: &Assets, models: Vec<SlotModel>) -> Self {
        let mut slots = Self {
            waiting: models,
            ..Self::default()
        };
        slots.start_catalog(assets);
        slots
    }

    fn start_catalog(&mut self, assets: &Assets) {
        if self.waiting.is_empty() {
            return;
        }
        let reader = OutfitReader::new(assets);
        self.catalog_load = Some(PoolLoad::start_as(
            TaskClass::Blocking,
            assets.tasks.as_ref(),
            &self.log,
            "select slot tables",
            move || SlotCatalog::read(&reader),
        ));
    }

    /// Starts the reads of the waiting models once the tables are there. Tables that fail leave every slot without a
    /// model.
    fn start_models(&mut self, assets: &Assets) {
        if self.catalog.is_none()
            && let Some(load) = &mut self.catalog_load
            && let Some(catalog) = load.poll()
        {
            self.catalog_load = None;
            match catalog {
                Ok(catalog) => self.catalog = Some(Arc::new(catalog)),
                Err(error) => {
                    tracing::warn!(%error, "the select slots' tables failed to load");
                    self.waiting.clear();
                }
            }
        }
        let Some(catalog) = &self.catalog else {
            return;
        };
        for model in std::mem::take(&mut self.waiting) {
            let (catalog, reader) = (Arc::clone(catalog), OutfitReader::new(assets));
            let slot = model.slot();
            let gate = self.gate(slot);
            let load = PoolLoad::start_as(
                TaskClass::Blocking,
                assets.tasks.as_ref(),
                &self.log,
                format!("select slot {slot}"),
                move || {
                    gate();
                    model.read(&catalog, &reader)
                },
            );
            self.loads.insert(slot, load);
        }
    }

    /// Once per frame, before the scene's update: builds each slot model whose reads have arrived, from memory and
    /// off the scene (ENG-041, [`SelectScene::stage_slot`]), and once a built model's textures and plug meshes have all
    /// finished, builds it again with the pieces that failed, which fall back to their slots' defaults. A model that
    /// fails to read or build, or whose fallback fails, is logged and left as it is: a slot never built shows nothing
    /// (ENG-056). Then, once the tables have arrived, queues the waiting models' reads, whose results the next frames
    /// take. Once every model is settled, shows them all in place of the scene's slot models, in this frame
    /// ([`SelectScene::swap_slots`], ENG-067). Never waits.
    pub(crate) fn update(&mut self, scene: &mut SelectScene, assets: &mut Assets) {
        if self.shown {
            return;
        }
        self.settle(scene, assets);
        let arrived: Vec<_> = self
            .loads
            .iter_mut()
            .filter_map(|(slot, load)| Some((*slot, load.poll()?)))
            .collect();
        for (slot, result) in arrived {
            self.loads.remove(&slot);
            let reads = match result {
                Ok(Some(reads)) => reads,
                Ok(None) => continue,
                Err(error) => {
                    tracing::warn!(slot, %error, "a select slot's model failed to load");
                    continue;
                }
            };
            let failed = BTreeSet::new();
            let staged = match scene.stage_slot(assets, &reads, &failed) {
                Ok(staged) => staged,
                Err(error) => {
                    tracing::warn!(slot, %error, "a select slot's model failed to build");
                    continue;
                }
            };
            self.built.insert(
                slot,
                Built {
                    reads,
                    failed,
                    staged: Some(staged),
                    streaming: true,
                },
            );
        }
        self.start_models(assets);
        if self.built_all() {
            let staged = self
                .built
                .values_mut()
                .filter_map(|built| built.staged.take())
                .collect();
            if let Err(error) = scene.swap_slots(staged) {
                tracing::warn!(%error, "the select slots' models failed to show");
            }
            self.shown = true;
        }
    }

    #[cfg(not(all(test, feature = "gpu", feature = "dev")))]
    fn gate(&self, _slot: u8) -> impl FnOnce() + Send + 'static {
        || {}
    }

    /// What the read of `slot`'s model waits for first: its gate's sender to drop ([`Self::gate_slot`]), at most 30 s.
    #[cfg(all(test, feature = "gpu", feature = "dev"))]
    fn gate(&self, slot: u8) -> impl FnOnce() + Send + 'static {
        let gate = self.gates.get(&slot).cloned();
        move || {
            if let Some(gate) = gate {
                let _ = gate
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .recv_timeout(std::time::Duration::from_secs(30));
            }
        }
    }

    /// Makes the read of `slot`'s model, once it runs, wait until the returned sender drops: a slow read.
    #[cfg(all(test, feature = "gpu", feature = "dev"))]
    pub(crate) fn gate_slot(&mut self, slot: u8) -> std::sync::mpsc::Sender<()> {
        let (open, gate) = std::sync::mpsc::channel();
        self.gates.insert(slot, Arc::new(std::sync::Mutex::new(gate)));
        open
    }

    /// How many slot models are built and staged, not yet shown.
    #[cfg(all(test, feature = "gpu", feature = "dev"))]
    pub(crate) fn staged(&self) -> usize {
        self.built.values().filter(|built| built.staged.is_some()).count()
    }

    /// How many slot model reads are queued or running.
    #[cfg(all(test, feature = "gpu", feature = "dev"))]
    pub(crate) fn reading(&self) -> usize {
        self.loads.len()
    }

    /// Whether the list's slot models are shown: every one built, its textures and plug meshes finished and its
    /// failed pieces fallen back, or failed, and all swapped into the scene. The character-select context's wait for
    /// the slot characters is then over (ENG-067, Q-2154).
    pub(crate) fn settled(&self) -> bool {
        self.shown
    }

    /// Whether every slot model is built, its textures and plug meshes finished and its failed pieces fallen back, or
    /// has failed (Q-2161).
    fn built_all(&self) -> bool {
        self.waiting.is_empty()
            && self.catalog_load.is_none()
            && self.loads.is_empty()
            && self.built.values().all(|built| !built.streaming)
    }

    /// The staged models' fallbacks: a model whose textures and plug meshes have finished is built again without the
    /// pieces that failed.
    fn settle(&mut self, scene: &mut SelectScene, assets: &mut Assets) {
        for (slot, built) in &mut self.built {
            if !built.streaming {
                continue;
            }
            let Some(failed) = built.staged.as_ref().and_then(StagedSlot::failed_pieces) else {
                continue;
            };
            built.streaming = false;
            if failed.is_empty() {
                continue;
            }
            built.failed.extend(failed);
            match scene.stage_slot(assets, &built.reads, &built.failed) {
                Ok(staged) => {
                    built.staged = Some(staged);
                    built.streaming = true;
                }
                Err(error) => tracing::warn!(slot, %error, "a select slot's model failed to fall back"),
            }
        }
    }
}
