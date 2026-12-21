class Fram < Formula
  desc "Cross-platform terminal multiplexer with a background server and TUI client"
  homepage "https://github.com/qijyc101/fram"
  version "0.1.0"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/qijyc101/fram/releases/download/v0.1.0/fram-v0.1.0-macos-arm64.tar.gz"
      sha256 "0000000000000000000000000000000000000000000000000000000000000000"
    end

    on_intel do
      url "https://github.com/qijyc101/fram/releases/download/v0.1.0/fram-v0.1.0-macos-x86_64.tar.gz"
      sha256 "0000000000000000000000000000000000000000000000000000000000000000"
    end
  end

  def install
    bin.install "fram"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/fram --version")
  end
end
