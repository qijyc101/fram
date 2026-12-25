class Fram < Formula
  desc "Cross-platform terminal multiplexer with a background server and TUI client"
  homepage "https://github.com/qijyc101/fram"
  version "0.4.1"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/qijyc101/fram/releases/download/v0.4.1/fram-v0.4.1-macos-arm64.tar.gz"
      sha256 "597047e5f32ebc8f59073c9388fc5a7ab1cd56b566566aaa7c9a7a8b248ac96b"
    end

    on_intel do
      url "https://github.com/qijyc101/fram/releases/download/v0.4.1/fram-v0.4.1-macos-x86_64.tar.gz"
      sha256 "b9ae354ac173bce50c20ed915981e6cb71106adb4d1317a4fdd372a3db11fcea"
    end
  end

  def install
    bin.install "fram"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/fram --version")
  end
end
