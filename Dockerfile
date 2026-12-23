# The daemon. How to use it is in the README.
FROM docker.io/library/rust:1.96-slim-trixie AS build
WORKDIR /ircling
COPY . .
RUN cargo build --release --locked -p irclingd

FROM docker.io/library/debian:trixie-slim
# To verify the certificates of the IRC servers, and to know the local time
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates tzdata && rm -rf /var/lib/apt/lists/*
COPY --from=build /ircling/target/release/irclingd /usr/local/bin/irclingd
# The configuration is the file /config/ircling, and the log and the tokens are in /data/ircling
ENV XDG_CONFIG_HOME=/config XDG_DATA_HOME=/data
# Any address of the container. Who can reach it is decided by who runs it, so never use --network host
ENV IRCLINGD_LISTEN=0.0.0.0:7667
USER 1000:1000
EXPOSE 7667
ENTRYPOINT ["/usr/local/bin/irclingd"]
