class Remcards < Formula
  desc "AI-native context efficiency engine: live code coordinates, surprisal memory, and distilled workflows"
  homepage "https://github.com/remcards/remcards"
  version "0.1.0"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/remcards/remcards/releases/download/v#{version}/remcards-v#{version}-aarch64-apple-darwin.tar.gz"
      sha256 "REPLACE_WITH_ARM64_SHA256"
    else
      url "https://github.com/remcards/remcards/releases/download/v#{version}/remcards-v#{version}-x86_64-apple-darwin.tar.gz"
      sha256 "REPLACE_WITH_X86_64_SHA256"
    end
  end

  on_linux do
    url "https://github.com/remcards/remcards/releases/download/v#{version}/remcards-v#{version}-x86_64-unknown-linux-gnu.tar.gz"
    sha256 "REPLACE_WITH_LINUX_SHA256"
  end

  def install
    bin.install "remcards"
  end

  test do
    assert_match "remcards", shell_output("#{bin}/remcards --version")
  end
end
