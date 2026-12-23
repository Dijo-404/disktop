use disktop_core::domain::actions::ActionOperation;
use disktop_core::domain::findings::FindingCategory;

use super::roots::{CACHE, CacheRoot, RootsProvider};

const ROOTS: &[CacheRoot] = &[
    CacheRoot {
        slug: "huggingface",
        path: ".cache/huggingface",
        title: "Hugging Face model and dataset store",
        evidence: "Downloaded weights and datasets, not disposable cache: some need a licence acceptance to fetch again.",
        regeneration_cost: "Re-downloaded, which is gigabytes per model and may need the original credentials.",
        active: true,
        ..CACHE
    },
    CacheRoot {
        slug: "ollama",
        path: ".ollama/models",
        title: "Ollama model store",
        evidence: "Pulled models. `ollama rm` removes one model at a time and knows what is still referenced.",
        regeneration_cost: "Re-pulled, which is gigabytes per model.",
        active: true,
        actions: &[ActionOperation::Manager],
    },
    CacheRoot {
        slug: "torch",
        path: ".cache/torch",
        title: "PyTorch hub cache",
        evidence: "Checkpoints downloaded by torch.hub and the pretrained model APIs.",
        regeneration_cost: "Re-downloaded on the next load of each checkpoint.",
        active: true,
        ..CACHE
    },
    CacheRoot {
        slug: "keras",
        path: ".keras",
        title: "Keras model and dataset store",
        evidence: "Downloaded weights and datasets, alongside the Keras configuration file.",
        regeneration_cost: "Re-downloaded on the next load.",
        active: true,
        ..CACHE
    },
    CacheRoot {
        slug: "whisper",
        path: ".cache/whisper",
        title: "Whisper model store",
        evidence: "Downloaded speech model weights.",
        regeneration_cost: "Re-downloaded, which is hundreds of megabytes per model.",
        active: true,
        ..CACHE
    },
    CacheRoot {
        slug: "transformers-legacy",
        path: ".cache/torch/transformers",
        title: "Transformers cache (older location)",
        evidence: "Where older Transformers releases kept downloaded weights.",
        regeneration_cost: "Re-downloaded on the next load.",
        active: true,
        ..CACHE
    },
];

pub fn create_ai_cache_provider() -> RootsProvider {
    RootsProvider {
        id: "cache.ai",
        version: 1,
        categories: &[FindingCategory::AiCache],
        what: "model stores",
        roots: ROOTS,
    }
}
