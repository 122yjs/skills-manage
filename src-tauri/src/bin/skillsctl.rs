fn main() {
    let args = std::env::args().skip(1).collect();
    match tauri::async_runtime::block_on(skills_manage_lib::cli::run(args)) {
        Ok(output) => println!("{output}"),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}
