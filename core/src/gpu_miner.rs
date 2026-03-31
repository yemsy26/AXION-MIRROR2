#[derive(Debug, Clone)]
pub struct GpuCollisionConfig {
    pub factory: [u8; 20],
    pub init_code_hash: [u8; 32],
    pub target: [u8; 20],
    pub start_salt: u64,
    pub blocks: u32,
    pub threads_per_block: u32,
}

#[cfg(feature = "cuda")]
mod imp {
    use super::GpuCollisionConfig;
    use anyhow::{anyhow, Result};
    use cust::context::CurrentContext;
    use cust::launch;
    use cust::prelude::*;
    use std::path::PathBuf;

    pub struct GpuCollisionEngine {
        stream: Stream,
        module: Module,
        context: Context,
    }

    impl GpuCollisionEngine {
        pub fn new(ptx_path: Option<PathBuf>) -> Result<Self> {
            cust::init(CudaFlags::empty())?;
            let device = Device::get_device(0)?;
            let context = Context::new(device)?;
            let resolved_ptx = resolve_ptx_path(ptx_path)?;
            let ptx = std::fs::read_to_string(&resolved_ptx)?;
            let module = Module::from_ptx(ptx, &[])?;
            let stream = Stream::new(StreamFlags::NON_BLOCKING, None)?;
            Ok(Self {
                stream,
                module,
                context,
            })
        }

        pub fn solve_exact_match(&self, config: &GpuCollisionConfig) -> Result<Option<u64>> {
            CurrentContext::set_current(&self.context)?;
            let function = self.module.get_function("create2_full_match_kernel")?;
            let factory = DeviceBuffer::from_slice(&config.factory)?;
            let init_code_hash = DeviceBuffer::from_slice(&config.init_code_hash)?;
            let target = DeviceBuffer::from_slice(&config.target)?;
            let result_salt = DeviceBuffer::from_slice(&[0u64])?;
            let found_flag = DeviceBuffer::from_slice(&[0i32])?;
            let grid = (config.blocks, 1u32, 1u32);
            let block = (config.threads_per_block, 1u32, 1u32);
            let start_salt = config.start_salt;
            let stream = &self.stream;

            // SAFETY: the kernel signature matches the argument list below, device buffers stay
            // alive for the whole launch, and execution is synchronized before any host-side read
            // of the output buffers. This keeps the FFI boundary narrow while preserving the low
            // overhead launch path required for brute-force GPU search workloads.
            unsafe {
                launch!(function<<<grid, block, 0, stream>>>(
                    factory.as_device_ptr(),
                    init_code_hash.as_device_ptr(),
                    target.as_device_ptr(),
                    start_salt,
                    result_salt.as_device_ptr(),
                    found_flag.as_device_ptr()
                ))?;
            }

            // Synchronization is explicit here because the caller consumes a scalar result
            // immediately after launch. Deferring synchronization would complicate ownership of
            // the output buffers for little benefit in this single-kernel query path.
            self.stream.synchronize()?;

            let mut found_host = [0i32; 1];
            let mut salt_host = [0u64; 1];
            found_flag.copy_to(&mut found_host)?;
            result_salt.copy_to(&mut salt_host)?;

            if found_host[0] != 0 {
                Ok(Some(salt_host[0]))
            } else {
                Ok(None)
            }
        }
    }

    pub fn cuda_available() -> bool {
        cust::init(CudaFlags::empty()).is_ok()
    }

    fn resolve_ptx_path(explicit_path: Option<PathBuf>) -> Result<PathBuf> {
        if let Some(path) = explicit_path {
            return Ok(path);
        }

        if let Some(path) = option_env!("AXION_CUDA_PTX") {
            return Ok(PathBuf::from(path));
        }

        Err(anyhow!(
            "AXION_CUDA_PTX is not set. Build with --features cuda so build.rs can compile the kernel, or pass an explicit PTX path."
        ))
    }
}

#[cfg(not(feature = "cuda"))]
mod imp {
    use super::GpuCollisionConfig;
    use anyhow::{anyhow, Result};
    use std::path::PathBuf;

    pub struct GpuCollisionEngine;

    impl GpuCollisionEngine {
        pub fn new(_ptx_path: Option<PathBuf>) -> Result<Self> {
            Err(anyhow!("CUDA feature is disabled at compile time"))
        }

        pub fn solve_exact_match(&self, _config: &GpuCollisionConfig) -> Result<Option<u64>> {
            Err(anyhow!("CUDA feature is disabled at compile time"))
        }
    }

    pub fn cuda_available() -> bool {
        false
    }
}

pub use imp::{cuda_available, GpuCollisionEngine};
