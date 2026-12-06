#[cfg(any(target_os = "trueos", test))]
mod control;
#[cfg(target_os = "trueos")]
mod media;
#[cfg(any(target_os = "trueos", test))]
mod tones;

#[cfg(target_os = "trueos")]
#[tokio::main(flavor = "current_thread")]
async fn main() {
    if let Err(error) = media::run().await {
        trueos::logl::log_record(
            trueos::logl::level::ERROR,
            "callex",
            format_args!("{error:#}"),
        );
    }
}

#[cfg(not(target_os = "trueos"))]
fn main() {
    eprintln!("Callex requires the TRUEOS audio service.");
}
