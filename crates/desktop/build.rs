fn main() {
    #[cfg(any(feature = "native", feature = "mobile"))]
    tauri_build::build();
}
