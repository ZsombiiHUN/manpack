# The Manpack server. From the top folder of the repository:
#
#   docker build -f packaging/Dockerfile -t manpack-server .
#   docker run -d --name manpack --restart unless-stopped -p 24800:24800/udp -v manpack:/data manpack-server
#   docker logs manpack
#
# The log has the admin key. A container cannot open the router's port by itself, except with --network host.
FROM rust:1-trixie AS build
WORKDIR /source
COPY . .
RUN cargo build --release --locked -p manpack-server && mkdir /data
RUN python3 packaging/licences.py THIRD-PARTY-LICENSES.txt "$(rustc --print host-tuple)" manpack-server

FROM gcr.io/distroless/cc-debian13:nonroot
COPY --from=build /source/target/release/manpack-server /usr/bin/manpack-server
COPY --from=build /source/LICENSE /usr/share/doc/manpack-server/LICENSE
COPY --from=build /source/THIRD-PARTY-LICENSES.txt /usr/share/doc/manpack-server/THIRD-PARTY-LICENSES.txt
COPY --from=build --chown=65532:65532 /data /data
USER 65532:65532
VOLUME /data
EXPOSE 24800/udp
ENTRYPOINT ["/usr/bin/manpack-server"]
CMD ["/data"]
