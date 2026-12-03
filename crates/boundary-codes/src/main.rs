#![forbid(unsafe_code)]
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:4343").await?;
    println!(
        "Boundary code service listening on 127.0.0.1:4343. Use an HTTPS reverse proxy for remote clients."
    );
    let service = boundary_codes::server::Service::default();
    let service = match std::env::var("BOUNDARY_TRUSTED_PROXIES") {
        Ok(raw) => {
            let proxies = raw
                .split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(|value| {
                    value.parse::<std::net::IpAddr>().map_err(|error| {
                        anyhow::anyhow!("invalid BOUNDARY_TRUSTED_PROXIES entry {value:?}: {error}")
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            service.with_trusted_proxies(proxies)
        }
        Err(_) => service,
    };
    axum::serve(
        listener,
        service
            .router()
            .into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await?;
    Ok(())
}
