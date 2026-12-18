use std::path::Path;

fn main() {
    let sources = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../third-party/libdeflate-1.27");
    println!("cargo:rerun-if-changed={}", sources.display());

    let lib = sources.join("lib");
    cc::Build::new()
        .std("c11")
        .files(
            [
                "utils.c",
                "x86/cpu_features.c",
                "arm/cpu_features.c",
                "deflate_decompress.c",
                "zlib_decompress.c",
                "adler32.c",
            ]
            .map(|file| lib.join(file)),
        )
        .compile("larp_deflate");
}
