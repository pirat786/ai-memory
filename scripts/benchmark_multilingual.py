"""Compare two aimem executables on isolated multilingual retrieval fixtures."""
import argparse
import os
import pathlib
import subprocess
import tempfile
import time

CASES = [
    ("weather", "py", [
        ("прогноз погоды", "weather_forecast"),
        ("velocidad del viento", "wind_speed"),
        ("température de l'eau", "water_temperature"),
        ("Luftdruck", "air_pressure"),
        ("月食", "lunar_eclipse"),
        ("качество воздуха", "air_quality"),
    ]),
    ("studio", "ts", [
        ("громкость звука", "audio_volume"),
        ("réduction du bruit", "noise_reduction"),
        ("duración de la canción", "song_duration"),
        ("Bildschirmhelligkeit", "screen_brightness"),
        ("画像の回転", "image_rotation"),
        ("обрезка видео", "video_trimming"),
    ]),
]


def measure(exe, root, env, cases):
    def run(*args):
        return subprocess.check_output([exe, *args], cwd=root, env=env, timeout=60).decode()

    run("code", "index")
    scores = [0, 0, 0]
    start = time.monotonic()
    for query, symbol in cases:
        answer = run("task", query)
        definitions = answer.split("## Code")[-1].split("##")[0].strip().splitlines()
        memory = run("search", query, "--project-only")
        hits = [bool(definitions and symbol in definitions[0]),
                any(symbol in line for line in definitions[:3]),
                symbol.replace("_", " ") in memory.lower()]
        scores = [total + int(hit) for total, hit in zip(scores, hits)]
        print(query, hits, definitions[:1], flush=True)
    print(exe.name, root.name, "top1/top3/memory", scores,
          "seconds", round(time.monotonic() - start, 2), flush=True)
    return scores


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("before", type=pathlib.Path)
    parser.add_argument("after", type=pathlib.Path)
    parser.add_argument("model", type=pathlib.Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as temp:
        for name, ext, cases in CASES:
            root = pathlib.Path(temp) / name
            root.mkdir()
            env = dict(os.environ, AIMEM_DATA_DIR=str(root.parent / (name + "-data")),
                       AIMEM_MODEL_DIR=str(args.model.resolve()))
            env.pop("AIMEM_INBOX_DIR", None)
            subprocess.run(["git", "init", "-q"], cwd=root, check=True)
            template = ("def {}():\n    pass\n" if ext == "py"
                        else "export function {}() {{}}\n")
            (root / ("module." + ext)).write_text(
                "".join(template.format(symbol) for _, symbol in cases), encoding="utf-8")
            for _, symbol in cases:
                subprocess.run([args.before.resolve(), "add", symbol.replace("_", " ")],
                               cwd=root, env=env, check=True, stdout=subprocess.DEVNULL)
            for exe in [args.before, args.after]:
                measure(exe.resolve(), root, env, cases)


if __name__ == "__main__":
    main()
