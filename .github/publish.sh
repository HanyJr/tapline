#!/usr/bin/env bash
# After Windows and Mac both built: publish this version's release and delete older drafts.
set -euo pipefail
API="https://api.github.com/repos/$REPO"
AUTH="Authorization: Bearer $GITHUB_TOKEN"
VERSION=$(node -p "require('./src-tauri/tauri.conf.json').version")
LIST=$(curl -fsS -H "$AUTH" "$API/releases?per_page=100")
ID=$(echo "$LIST" | node -e "let d='';process.stdin.on('data',c=>d+=c).on('end',()=>{const r=JSON.parse(d).find(x=>x.tag_name==='v'+process.argv[1]);console.log(r?r.id:'')})" "$VERSION")
[ -n "$ID" ] || { echo "Release v$VERSION not found"; exit 1; }
curl -fsS -X PATCH -H "$AUTH" -H "Content-Type: application/json" -d '{"draft":false,"make_latest":"true"}' "$API/releases/$ID" -o /dev/null -w "publish HTTP %{http_code}\n"
echo "Published v$VERSION"
for OLD in $(echo "$LIST" | node -e "let d='';process.stdin.on('data',c=>d+=c).on('end',()=>{JSON.parse(d).filter(x=>x.draft&&x.id!=+process.argv[1]).forEach(x=>console.log(x.id))})" "$ID"); do
  curl -fsS -X DELETE -H "$AUTH" "$API/releases/$OLD" && echo "Deleted old draft $OLD"
done
