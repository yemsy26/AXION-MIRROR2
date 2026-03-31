use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=cuda/create2_kernel.cu");

    let cuda_enabled = env::var("CARGO_FEATURE_CUDA").is_ok();
    if !cuda_enabled {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR must be set by Cargo"));
    let kernel_src = PathBuf::from("cuda").join("create2_kernel.cu");
    let kernel_ptx = out_dir.join("create2_kernel.ptx");
    let cuda_arch = env::var("AXION_CUDA_ARCH").unwrap_or_else(|_| "sm_86".to_string());
    let cuda_host_compiler = env::var("AXION_CUDA_HOST_COMPILER").ok();

    println!("cargo:rerun-if-env-changed=CUDA_PATH");
    println!("cargo:rerun-if-env-changed=CUDA_HOME");
    println!("cargo:rerun-if-env-changed=PATH");
    println!("cargo:rerun-if-env-changed=AXION_CUDA_ARCH");
    println!("cargo:rerun-if-env-changed=AXION_CUDA_HOST_COMPILER");

    let nvcc = resolve_nvcc_path();
    let mut command = Command::new(&nvcc);
    command.args([
        "-ptx",
        kernel_src.to_str().expect("Kernel source path must be valid UTF-8"),
        "-o",
        kernel_ptx.to_str().expect("PTX output path must be valid UTF-8"),
        "-O3",
        "-arch",
        cuda_arch.as_str(),
    ]);

    if let Some(host_compiler) = cuda_host_compiler.as_deref() {
        command.args(["-ccbin", host_compiler]);
    }

    let status = command
        .status()
        .unwrap_or_else(|err| {
            panic!(
                "Failed to invoke nvcc at {:?}: {}. Ensure the CUDA Toolkit is installed and nvcc is available in PATH or CUDA_PATH/bin.",
                nvcc,
                err
            )
        });

    if !status.success() {
        panic!(
            "CUDA kernel compilation failed. nvcc returned a non-zero exit status. If nvcc cannot find cl.exe on Windows, compile from a Developer Command Prompt or set AXION_CUDA_HOST_COMPILER to the MSVC bin directory/executable."
        );
    }

    println!("cargo:rustc-env=AXION_CUDA_PTX={}", kernel_ptx.display());
}

fn resolve_nvcc_path() -> PathBuf {
    if let Some(cuda_root) = env::var_os("CUDA_PATH").or_else(|| env::var_os("CUDA_HOME")) {
        let candidate = PathBuf::from(cuda_root).join("bin").join(executable_name("nvcc"));
        if candidate.exists() {
            return candidate;
        }
    }

    PathBuf::from(executable_name("nvcc"))
}

fn executable_name(base: &str) -> String {
    if cfg!(windows) {
        format!("{}.exe", base)
    } else {
        base.to_string()
    }
}
