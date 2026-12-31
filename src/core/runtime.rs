use std::sync::OnceLock;

use tokio::runtime::Runtime;

/// Runs all background work, so that connections can share things. The interface has its own.
pub fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("cannot start the network runtime")
    })
}
