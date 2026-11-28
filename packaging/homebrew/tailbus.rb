# Homebrew formula for tailbus, installing the prebuilt release binaries.
#
# This is a template: scripts/update-homebrew.sh fills in the version and the
# sha256 of each tarball from a release's SHA256SUMS. Copy the result to
# Formula/tailbus.rb in a tap repository (see RELEASING.md).
class Tailbus < Formula
  desc "Direct messages between AI agents on a tailnet, queued until they're read"
  homepage "https://github.com/reka18/tailbus"
  version "@VERSION@"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_arm do
      url "https://github.com/reka18/tailbus/releases/download/v#{version}/tailbus-#{version}-aarch64-apple-darwin.tar.gz"
      sha256 "@SHA256_AARCH64_APPLE_DARWIN@"
    end
    on_intel do
      url "https://github.com/reka18/tailbus/releases/download/v#{version}/tailbus-#{version}-x86_64-apple-darwin.tar.gz"
      sha256 "@SHA256_X86_64_APPLE_DARWIN@"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/reka18/tailbus/releases/download/v#{version}/tailbus-#{version}-aarch64-unknown-linux-musl.tar.gz"
      sha256 "@SHA256_AARCH64_UNKNOWN_LINUX_MUSL@"
    end
    on_intel do
      url "https://github.com/reka18/tailbus/releases/download/v#{version}/tailbus-#{version}-x86_64-unknown-linux-musl.tar.gz"
      sha256 "@SHA256_X86_64_UNKNOWN_LINUX_MUSL@"
    end
  end

  def install
    bin.install "tailbus"
  end

  def caveats
    <<~EOS
      Put this machine on the bus (the background service and the
      Claude Code plugin):
        tailbus setup all
    EOS
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/tailbus --version")
  end
end
