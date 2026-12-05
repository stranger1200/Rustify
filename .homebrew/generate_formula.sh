#!/bin/bash

set -eo pipefail

REPO_OWNER="stranger1200"
REPO_NAME="Rustify"

cat <<EOF
cask "rustify" do
  version :latest
  sha256 :no_check

  url "https://github.com/${REPO_OWNER}/${REPO_NAME}/releases/latest/download/Rustify.dmg"
  name "Rustify"
  desc "Fast and native unofficial Spotify client"
  homepage "https://github.com/${REPO_OWNER}/${REPO_NAME}/"

  depends_on macos: ">= :big_sur"

  app "Rustify.app"

  zap trash: [
    "~/Library/Application Support/Rustify",
    "~/Library/Caches/com.stranger1200.rustify",
    "~/Library/Caches/Rustify",
    "~/Library/HTTPStorages/com.stranger1200.rustify",
    "~/Library/Preferences/com.stranger1200.rustify.plist",
    "~/Library/Saved Application State/com.stranger1200.rustify.savedState",
  ]
end
EOF
