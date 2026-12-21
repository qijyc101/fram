class Fram < Formula
  desc "Cross-platform terminal multiplexer with a background server and TUI client"
  homepage "https://github.com/qijyc101/fram"
  version "0.2.0"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/qijyc101/fram/releases/download/v0.2.0/fram-v0.2.0-macos-arm64.tar.gz"
      sha256 "2353c63785ce10235c71e310c078269f1caae577edce0aaa3f2c92da09da1af8"
    end

    on_intel do
      url "https://github.com/qijyc101/fram/releases/download/v0.2.0/fram-v0.2.0-macos-x86_64.tar.gz"
      sha256 "290153ef4aa108a9dc8dece243ec2af57328e369dad26fa5025123408c494b58"
    end
  end

  def install
    bin.install "fram"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/fram --version")
  end
end
