"""One synthetic delivery, lookup and deletion for the Rust real_wire test."""

import json
from pathlib import Path
import sys

# Python isolated mode omits the script directory. Import only our sibling.
sys.path.insert(0, str(Path(__file__).resolve().parent))
from benchmark import LocalHTTP, QUESTIONS, Trial, require, wire


class Capture(LocalHTTP):
    """Only keep the adapter exchanges, in memory, until the Rust test consumes them."""

    def __init__(self, port):
        super().__init__(port)
        self.frames = []

    def request(self, method, path, body):
        status, reply = super().request(method, path, body)
        if any(segment in path for segment in ("/memories", "/operations/", "/documents/")):
            require(status == 200, "provider request failed")
            self.frames.append({
                "method": method, "path": path, "body": json.loads(body) if body else None,
                "response": json.loads(reply),
            })
        return status, reply


def capture(port):
    trial = Trial(Capture(port))
    trial.banks = {"S": trial.banks["S"]}
    revision = trial.rev["d1"]
    try:
        trial.setup()
        trial.retain("d1")
        question = QUESTIONS["date"][1]
        hits = list(trial.candidates("S", question))
        require(len(hits) == 1 and hits[0][0] == "d1", "expected a single labeled hit")
        require(hits[0][1].get("type") in ("world","experience"), "wrong candidate type")
        result = trial.call("DELETE", "S", "/documents/" + revision)
        require(result["memory_units_deleted"] == 1, "unexpected deletion count")
        require(not trial.units("d1"), "erased unit survived")
        require(not list(trial.candidates("S", question)), "stale hit")
    finally:
        require(trial.close() == 0, "bank cleanup failed")
    return {"vault": trial.banks["S"].removeprefix("v-"), "revision": revision,
            "frames": trial.transport.frames}


if __name__ == "__main__":
    if not sys.flags.isolated or len(sys.argv) != 2 or not sys.argv[1].isdigit():
        raise SystemExit("python3 -I -B wire.py DISPOSABLE_PORT")
    number = int(sys.argv[1])
    require(1024 <= number <= 65535, "invalid port")
    sys.stdout.buffer.write(wire(capture(number)))
