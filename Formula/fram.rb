class Fram < Formula
  desc "Cross-platform terminal multiplexer with a background server and TUI client"
  homepage "https://github.com/qijyc101/fram"
  version "0.3.2"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/qijyc101/fram/releases/download/v0.3.2/fram-v0.3.2-macos-arm64.tar.gz"
      sha256 "343c41df5465fe37c78209a08887b031ce3c08448491f7c615b2d5298921214b"
    end

    on_intel do
      url "https://github.com/qijyc101/fram/releases/download/v0.3.2/fram-v0.3.2-macos-x86_64.tar.gz"
      sha256 "4ea0b0fc4b537c5cda0ba05b08b022cfdcacef56cd8f3dd3988f8b9157d10226"
    end
  end

  def install
    bin.install "fram"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/fram --version")
  end
end
