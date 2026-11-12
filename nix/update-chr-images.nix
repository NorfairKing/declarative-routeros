{ writeShellApplication
, curl
, jq
, coreutils
}:
# MikroTik publishes no list of its images, so this asks for each release in
# turn: every minor version of RouterOS 7 up to the newest stable one, and its
# patch releases until two in a row are missing.
writeShellApplication {
  name = "update-chr-images";
  runtimeInputs = [ curl jq coreutils ];
  text = ''
    base=https://download.mikrotik.com/routeros
    newest="$(curl --fail --silent --show-error https://upgrade.mikrotik.com/routeros/NEWESTa7.stable | cut -d' ' -f1)"
    newest_minor="''${newest#7.}"
    newest_minor="''${newest_minor%%.*}"

    images='{}'
    for minor in $(seq 1 "$newest_minor"); do
      patch=0
      misses=0
      while [ "$misses" -lt 2 ]; do
        version="7.$minor"
        if [ "$patch" -gt 0 ]; then version="7.$minor.$patch"; fi
        file="chr-$version-arm64.img.zip"
        url="$base/$version/$file"
        answer="$(curl --silent --show-error --location --max-time 60 --write-out '\n%{http_code}' "$url.sha256")"
        code="$(tail -n 1 <<<"$answer")"
        case "$code" in
          200)
            read -r sha256 name <<<"$(head -n 1 <<<"$answer")"
            # A missing image would otherwise be recorded as a page that says so.
            if [ "$name" != "$file" ] || ! [[ "$sha256" =~ ^[0-9a-f]{64}$ ]]; then
              echo "$url.sha256 is not a checksum of $file: $answer" >&2
              exit 1
            fi
            images="$(jq --arg v "$version" --arg u "$url" --arg s "$sha256" '.[$v] = { url: $u, sha256: $s }' <<<"$images")"
            echo "$version" >&2
            misses=0
            ;;
          404)
            misses=$((misses + 1))
            ;;
          *)
            # Anything else might be an image that is there, so a list without
            # it would be wrong rather than short.
            echo "$url.sha256 answered $code" >&2
            exit 1
            ;;
        esac
        patch=$((patch + 1))
      done
    done

    if [ "$(jq --arg v "$newest" 'has($v)' <<<"$images")" != true ]; then
      echo "MikroTik's newest stable RouterOS, $newest, has no arm64 image" >&2
      exit 1
    fi
    jq --sort-keys . <<<"$images"
  '';
}
