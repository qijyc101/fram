class Fram < Formula
  desc "Cross-platform terminal multiplexer with a background server and TUI client"
  homepage "https://github.com/qijyc101/fram"
  version "0.4.2"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/qijyc101/fram/releases/download/v0.4.2/fram-v0.4.2-macos-arm64.tar.gz"
      sha256 "835f78a89dc19600ae366a3c1dde1206a9b84585f22d0d84f7ba3619fa2ea8e6"
    end

    on_intel do
      url "https://github.com/qijyc101/fram/releases/download/v0.4.2/fram-v0.4.2-macos-x86_64.tar.gz"
      sha256 "ddf6ce869131a4b0e0f9a8f182004c36bd9f4a76565d178729fcc87d33c0c79b"
    end
  end

  def install
    bin.install "fram"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/fram --version")
  end
end
