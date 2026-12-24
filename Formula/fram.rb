class Fram < Formula
  desc "Cross-platform terminal multiplexer with a background server and TUI client"
  homepage "https://github.com/qijyc101/fram"
  version "0.4.0"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/qijyc101/fram/releases/download/v0.4.0/fram-v0.4.0-macos-arm64.tar.gz"
      sha256 "6f0aab4e22ed09ccaadc214e1f13f1f271c701a8496ae633971cb20ee37b5ad5"
    end

    on_intel do
      url "https://github.com/qijyc101/fram/releases/download/v0.4.0/fram-v0.4.0-macos-x86_64.tar.gz"
      sha256 "c225794440c9d1a898c19b40d54ffb604eb34b11d561ea0f98da1ad0315422e7"
    end
  end

  def install
    bin.install "fram"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/fram --version")
  end
end
