# Renders .SRCINFO beside the PKGBUILD in each dir it is given (default: the
# Tauri app's two under /out) with Arch's own makepkg; Debian's 6.0.2 fails on
# these PKGBUILDs. amd64 only, but a two-second bash step, so emulation speed
# does not matter.
FROM archlinux:base

# makepkg refuses to run as root.
RUN useradd --create-home --uid 1000 builder
USER builder
ENTRYPOINT ["sh", "-c", "for d in \"$@\"; do (cd \"$d\" && makepkg --printsrcinfo > .SRCINFO) || exit 1; done", "srcinfo"]
CMD ["/out/aur", "/out/aur-server"]
