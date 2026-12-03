cask "@CASK@" do
  version "@VERSION@"
  sha256 "@SHA256@"

  url "https://github.com/@RELEASES_REPO@/releases/download/v#{version}/@ASSET_PREFIX@_#{version}_aarch64.dmg"
  name "@PRODUCT_NAME@"
  desc "Native desktop app for spec-driven development"
  homepage "@HOMEPAGE@"

  # The app updates itself with a signed in-app updater, so Homebrew shouldn't
  # treat a self-updated copy as outdated.
  auto_updates true

  app "@MAC_APP@"
end
