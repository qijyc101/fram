class Fram < Formula
  desc "Cross-platform terminal multiplexer with a background server and TUI client"
  homepage "https://github.com/qijyc101/fram"
  version "0.3.0"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/qijyc101/fram/releases/download/v0.3.0/fram-v0.3.0-macos-arm64.tar.gz"
      sha256 "9dda18f18d27ea33161bba900119a763a61be5809f6690b2c44853ce4fef8d18"
    end

    on_intel do
      url "https://github.com/qijyc101/fram/releases/download/v0.3.0/fram-v0.3.0-macos-x86_64.tar.gz"
      sha256 "b9d2d887d54358686249ac84185c055d96f781126cde7aa839d11de5d56cf1cd"
    end
  end

  def install
    bin.install "fram"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/fram --version")
  end
end
