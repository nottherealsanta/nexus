window.OPTIONS = {
  "music": {
    "a": {
      "path": "music_a.wav",
      "seed": 11,
      "bpm": 126,
      "duration": 149.6,
      "lufs": -16.0,
      "description": "Synthwave: gated-snare four-on-the-floor, arps, soaring lead; retro and driving. Ends with ~2 s silence."
    },
    "b": {
      "path": "music_b.wav",
      "seed": 22,
      "bpm": 124,
      "duration": 149.76,
      "lufs": -16.0,
      "description": "Future garage/house: crisp hats, plucky hook, big builds and drops; widest dynamics (LRA 13.9). Fades to near silence at the end."
    },
    "c": {
      "path": "music_c.wav",
      "seed": 33,
      "bpm": 128,
      "duration": 150.0,
      "lufs": -16.0,
      "description": "Progressive house (current music.wav): rolling bass, euphoric synth melody, risers; no silences, ends loud."
    },
    "d": {
      "path": "music_d.wav",
      "seed": 44,
      "bpm": 118,
      "duration": 149.64,
      "lufs": -16.0,
      "description": "Funky nu-disco: slap bass, brass stabs, disco drums; feel-good, flat dynamics (LRA 3.3). Ends with ~4 s of silence."
    },
    "e": {
      "path": "music_e.wav",
      "seed": 55,
      "bpm": 172,
      "duration": 149.84,
      "lufs": -16.0,
      "description": "Liquid drum and bass: fast breakbeat, sub bass, bright pads; very fast, no silences."
    }
  },
  "voices": {
    "nina": {
      "dir": "vo/",
      "durations": {
        "01": 8.64,
        "02": 14.72,
        "03": 9.52,
        "04": 16.24,
        "05": 11.92,
        "06": 13.6,
        "07": 7.52,
        "08": 9.28,
        "09": 15.6,
        "10": 6.08
      },
      "lufs_scene01": -15.7,
      "over_slot": [],
      "description": "default female voice, clear and bright"
    },
    "jon": {
      "dir": "vo/jon/",
      "durations": {
        "01": 8.88,
        "02": 14.88,
        "03": 9.6,
        "04": 18.08,
        "05": 11.52,
        "06": 11.04,
        "07": 7.04,
        "08": 9.6,
        "09": 15.6,
        "10": 6.08
      },
      "lufs_scene01": -15.0,
      "over_slot": [],
      "description": "male, wry/relaxed"
    },
    "sofia": {
      "dir": "vo/sofia/",
      "durations": {
        "01": 10.08,
        "02": 17.2,
        "03": 10.48,
        "04": 18.48,
        "05": 12.16,
        "06": 13.2,
        "07": 7.44,
        "08": 10.48,
        "09": 18.0,
        "10": 6.72
      },
      "lufs_scene01": -21.6,
      "over_slot": [
        1
      ],
      "description": "female, warm"
    },
    "maya": {
      "dir": "vo/maya/",
      "durations": {
        "01": 10.16,
        "02": 17.28,
        "03": 11.36,
        "04": 18.4,
        "05": 12.32,
        "06": 12.88,
        "07": 7.76,
        "08": 10.08,
        "09": 17.52,
        "10": 6.96
      },
      "lufs_scene01": -16.3,
      "over_slot": [
        1
      ],
      "description": "female, distinct timbre"
    }
  },
  "current": {
    "music": "c",
    "voice": "nina"
  },
  "styles": [
    "../renders/style_503.mp4",
    "../renders/style_506.mp4",
    "../renders/style_507.mp4",
    "../renders/style_528.mp4",
    "../renders/style_leaf.mp4"
  ],
  "audio_files": [
    "../audio/music.wav",
    "../audio/music_a.wav",
    "../audio/music_b.wav",
    "../audio/music_c.wav",
    "../audio/music_d.wav",
    "../audio/music_e.wav",
    "../audio/sfx/click_1.wav",
    "../audio/sfx/click_2.wav",
    "../audio/sfx/impact_1.wav",
    "../audio/sfx/impact_2.wav",
    "../audio/sfx/riser_1.wav",
    "../audio/sfx/riser_2.wav",
    "../audio/sfx/whoosh_1.wav",
    "../audio/sfx/whoosh_2.wav",
    "../audio/vo/01.wav",
    "../audio/vo/02.wav",
    "../audio/vo/03.wav",
    "../audio/vo/04.wav",
    "../audio/vo/05.wav",
    "../audio/vo/06.wav",
    "../audio/vo/07.wav",
    "../audio/vo/08.wav",
    "../audio/vo/09.wav",
    "../audio/vo/10.wav",
    "../audio/vo/jon/01.wav",
    "../audio/vo/jon/02.wav",
    "../audio/vo/jon/03.wav",
    "../audio/vo/jon/04.wav",
    "../audio/vo/jon/05.wav",
    "../audio/vo/jon/06.wav",
    "../audio/vo/jon/07.wav",
    "../audio/vo/jon/08.wav",
    "../audio/vo/jon/09.wav",
    "../audio/vo/jon/10.wav",
    "../audio/vo/maya/01.wav",
    "../audio/vo/maya/02.wav",
    "../audio/vo/maya/03.wav",
    "../audio/vo/maya/04.wav",
    "../audio/vo/maya/05.wav",
    "../audio/vo/maya/06.wav",
    "../audio/vo/maya/07.wav",
    "../audio/vo/maya/08.wav",
    "../audio/vo/maya/09.wav",
    "../audio/vo/maya/10.wav",
    "../audio/vo/sofia/01.wav",
    "../audio/vo/sofia/02.wav",
    "../audio/vo/sofia/03.wav",
    "../audio/vo/sofia/04.wav",
    "../audio/vo/sofia/05.wav",
    "../audio/vo/sofia/06.wav",
    "../audio/vo/sofia/07.wav",
    "../audio/vo/sofia/08.wav",
    "../audio/vo/sofia/09.wav",
    "../audio/vo/sofia/10.wav",
    "../audio/vo/voice_test_bob.wav",
    "../audio/vo/voice_test_jon.wav",
    "../audio/vo/voice_test_nina.wav",
    "../audio/vo/voice_test_sofia.wav"
  ]
};
