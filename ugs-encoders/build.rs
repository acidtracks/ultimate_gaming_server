use std::env;
use std::path::PathBuf;

fn main() {
	println!("cargo:rerun-if-changed=src/nvenc/cuda/wrapper.h");

	let cuda = pkg_config::Config::new()
		.probe("cuda")
		.expect("pkg-config could not find the `cuda` (CUDA Driver Library) package");

	let bindings = bindgen::Builder::default()
		.header("src/nvenc/cuda/wrapper.h")
		.clang_args(cuda.include_paths.iter().map(|path| format!("-I{}", path.display())))
		.allowlist_function("cuInit")
		.allowlist_function("cuDeviceGet")
		.allowlist_function("cuDeviceGetAttribute")
		.allowlist_function("cuDevicePrimaryCtxRetain")
		// cuda.h #defines the unversioned name to this at the declaration
		// site, so this is the symbol that actually exists post-preprocessing.
		.allowlist_function("cuDevicePrimaryCtxRelease_v2")
		.allowlist_function("cuCtxPushCurrent_v2")
		.allowlist_function("cuCtxPopCurrent_v2")
		.allowlist_function("cuImportExternalMemory")
		.allowlist_function("cuExternalMemoryGetMappedBuffer")
		.allowlist_function("cuDestroyExternalMemory")
		.allowlist_function("cuMemFree_v2")
		.allowlist_function("cuMemcpyDtoH_v2")
		.allowlist_function("cuMemcpy2D_v2")
		.allowlist_function("cuModuleLoadData")
		.allowlist_function("cuModuleGetFunction")
		.allowlist_function("cuModuleUnload")
		.allowlist_function("cuLaunchKernel")
		.allowlist_function("cuStreamSynchronize")
		.allowlist_function("cuGetErrorString")
		.allowlist_type("CUresult")
		.allowlist_type("CUexternalMemoryHandleType")
		.allowlist_type("CUDA_EXTERNAL_MEMORY_HANDLE_DESC.*")
		.allowlist_type("CUDA_EXTERNAL_MEMORY_BUFFER_DESC.*")
		.allowlist_type("CUdevice_v1")
		.allowlist_type("CUdevice_attribute")
		.allowlist_type("CUDA_MEMCPY2D.*")
		.allowlist_type("CUmemorytype.*")
		.default_enum_style(bindgen::EnumVariation::Rust { non_exhaustive: false })
		.derive_default(true)
		.generate()
		.expect("failed to generate CUDA driver API bindings");

	let out_path = PathBuf::from(env::var("OUT_DIR").unwrap());
	bindings
		.write_to_file(out_path.join("cuda_bindings.rs"))
		.expect("failed to write CUDA driver API bindings");

	for path in &cuda.link_paths {
		println!("cargo:rustc-link-search=native={}", path.display());
	}
	for lib in &cuda.libs {
		println!("cargo:rustc-link-lib=dylib={lib}");
	}

	let nvcc = env::var("NVCC").unwrap_or_else(|_| "nvcc".to_string());
	let cu_src = PathBuf::from("src/nvenc/cuda/color_convert.cu");
	if cu_src.exists() {
		println!("cargo:rerun-if-changed=src/nvenc/cuda/color_convert.cu");
		let ptx_path = out_path.join("color_convert.ptx");
		let status = std::process::Command::new(&nvcc)
			.arg("--ptx")
			.arg(&cu_src)
			.arg("-o")
			.arg(&ptx_path)
			.status()
			.unwrap_or_else(|err| panic!("failed to invoke `{nvcc}`: {err}"));
		assert!(status.success(), "`{nvcc} --ptx` failed for {cu_src:?}");
	}
}
