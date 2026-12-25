#[tokio::main]
async fn main() {
    match lumen_engine::agents::harness::cli::run().await {
        Ok(answer) => println!("{answer}"),
        Err(reason) => {
            eprintln!("prism: {reason}");
            std::process::exit(1);
        }
    }
}
