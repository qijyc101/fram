class Fram < Formula
  desc "Cross-platform terminal multiplexer with a background server and TUI client"
  homepage "https://github.com/qijyc101/fram"
  version "0.3.1"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/qijyc101/fram/releases/download/v0.3.1/fram-v0.3.1-macos-arm64.tar.gz"
      sha256 "2747158b105c6b4936ab27b3979825d9c1e644cbde368b5e3d501360247662e7"
    end

    on_intel do
      url "https://github.com/qijyc101/fram/releases/download/v0.3.1/fram-v0.3.1-macos-x86_64.tar.gz"
      sha256 "7bb971c381638f4d27328ec74aafe3cb6112d76ec765bd91a789c885ec1be7dd"
    end
  end

  def install
    bin.install "fram"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/fram --version")
  end
end
