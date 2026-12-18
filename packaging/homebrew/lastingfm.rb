# Homebrew formula for lasting.fm. Copy it into a tap repository
# (e.g. homebrew-tap/Formula/lastingfm.rb) and install with:
#   brew install --HEAD <user>/tap/lastingfm
#
# At the first tagged release, add the stable source next to `head`:
#   url "https://github.com/<user>/lasting.fm/archive/refs/tags/v<version>.tar.gz"
#   sha256 "<shasum -a 256 of that tarball>"
class Lastingfm < Formula
  desc "Lightweight Last.fm scrobbler daemon for Apple Music"
  homepage "https://github.com/rogeriopvl/lasting.fm"
  license "MIT"
  head "https://github.com/rogeriopvl/lasting.fm.git", branch: "main"

  depends_on "rust" => :build
  depends_on :macos

  def install
    system "cargo", "install", *std_cargo_args
  end

  # No `service` block on purpose: `lastingfm install` writes its own LaunchAgent
  # (spec SYS-30), and a second one from `brew services` would run alongside it.
  def caveats
    <<~EOS
      To start scrobbling, now and at every login:
        lastingfm auth
        lastingfm install

      After `brew upgrade lastingfm`, run `lastingfm install` again so the
      background agent restarts with the new version.

      Do not use `brew services` with lastingfm.
    EOS
  end

  test do
    # A HEAD build's version is HEAD-<sha>, so only a stable build can match it.
    assert_match(build.stable? ? version.to_s : "lastingfm", shell_output("#{bin}/lastingfm --version"))
    assert_match "lastingfm", shell_output("#{bin}/lastingfm --help")
  end
end
