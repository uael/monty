# === maketrans: dict form ===
assert str.maketrans({'a': 'b', 98: None, 'c': 100}) == {97: 'b', 98: None, 99: 100}
assert str.maketrans({}) == {}
assert str.maketrans({'a': 1.5}) == {97: 1.5}

# === maketrans: string forms ===
assert str.maketrans('abc', 'xyz') == {97: 120, 98: 121, 99: 122}
assert str.maketrans('ab', 'xy', 'cd') == {97: 120, 98: 121, 99: None, 100: None}
assert str.maketrans('a', 'b', 'a') == {97: None}
assert str.maketrans('', '') == {}
assert 'abc'.maketrans('a', 'b') == {97: 98}
assert str.maketrans('é', '€') == {233: 8364}

# === maketrans: errors ===
try:
    str.maketrans('ab', 'xyz')
    assert False, 'expected ValueError'
except ValueError as e:
    assert str(e) == 'the first two maketrans arguments must have equal length'

try:
    str.maketrans({'ab': 1})
    assert False, 'expected ValueError'
except ValueError as e:
    assert str(e) == 'string keys in translatetable must be of length 1'

try:
    str.maketrans([1])
    assert False, 'expected TypeError'
except TypeError as e:
    assert str(e) == 'if you give only one argument to maketrans it must be a dict'

try:
    str.maketrans(1, 'a')
    assert False, 'expected TypeError'
except TypeError as e:
    assert str(e) == 'first maketrans argument must be a string if there is a second argument'

try:
    str.maketrans('a', 1)
    assert False, 'expected TypeError'
except TypeError as e:
    assert str(e) == 'maketrans() argument 2 must be str, not int'

try:
    str.maketrans('a', 'b', 1)
    assert False, 'expected TypeError'
except TypeError as e:
    assert str(e) == 'maketrans() argument 3 must be str, not int'

try:
    str.maketrans()
    assert False, 'expected TypeError'
except TypeError as e:
    assert str(e) == 'maketrans expected at least 1 argument, got 0'

try:
    str.maketrans('a', 'b', 'c', 'd')
    assert False, 'expected TypeError'
except TypeError as e:
    assert str(e) == 'maketrans expected at most 3 arguments, got 4'

try:
    str.maketrans({1.5: 'a'})
    assert False, 'expected TypeError'
except TypeError as e:
    assert str(e) == 'keys in translate table mustbe strings or integers'

try:
    str.maketrans(x='a')
    assert False, 'expected TypeError'
except TypeError as e:
    assert str(e) == 'str.maketrans() takes no keyword arguments'

# === translate: mappings ===
assert 'hello'.translate({104: 'J', 101: None, 108: 'LL'}) == 'JLLLLo'
assert 'abc'.translate(['x', 'y']) == 'abc'
assert 'abc'.translate('XYZ') == 'abc'
assert 'aaa'.translate({97: 'xy'}) == 'xyxyxy'
assert ''.translate({}) == ''
assert 'abc'.translate({97: True}) == '\x01bc'
assert 'abc'.translate({97: 120}) == 'xbc'
assert 'abc'.translate(str.maketrans('abc', 'xyz')) == 'xyz'
assert 'abc'.translate(str.maketrans('', '', 'b')) == 'ac'
assert 'é€😀'.translate({233: 'e', 8364: 'E', 128512: None}) == 'eE'
assert 'ab'.translate({97: 0x10FFFF}) == '\U0010ffffb'


class Table:
    def __getitem__(self, key):
        if key == 97:
            return 'A'
        raise KeyError('missing') from ValueError('cause')


assert 'abca'.translate(Table()) == 'AbcA'

# === translate: errors ===
try:
    'abc'.translate({97: 1.5})
    assert False, 'expected TypeError'
except TypeError as e:
    assert str(e) == 'character mapping must return integer, None or str'

try:
    'abc'.translate({97: b'x'})
    assert False, 'expected TypeError'
except TypeError as e:
    assert str(e) == 'character mapping must return integer, None or str'

for bad in (0x110000, -1, 2**70):
    try:
        'abc'.translate({97: bad})
        assert False, 'expected ValueError'
    except ValueError as e:
        assert str(e) == 'character mapping must be in range(0x110000)'

try:
    'abc'.translate(5)
    assert False, 'expected TypeError'
except TypeError as e:
    assert str(e) == "'int' object is not subscriptable"

try:
    'abc'.translate()
    assert False, 'expected TypeError'
except TypeError as e:
    assert str(e) == 'str.translate() takes exactly one argument (0 given)'

try:
    'abc'.translate(table={})
    assert False, 'expected TypeError'
except TypeError as e:
    assert str(e) == 'str.translate() takes no keyword arguments'


class Boom:
    def __getitem__(self, key):
        raise RuntimeError('boom')


try:
    'abc'.translate(Boom())
    assert False, 'expected RuntimeError'
except RuntimeError as e:
    assert str(e) == 'boom'


# === str.translate() ===
assert 'abc'.translate({97: 'X', 98: None, 99: 100}) == 'Xd', 'str, None and int values'
assert 'abc'.translate({}) == 'abc', 'an empty table keeps each character'
assert 'ab'.translate({97: True}) == '\x01b', 'a bool counts as an int'
assert 'aé'.translate({233: 'e'}) == 'ae', 'non-ASCII keys'
assert 'abc'.translate({97: 'xyz'}) == 'xyzbc', 'a str of many characters'
assert 'abc'.translate(['x', 'y', 'z'] * 40) == 'yzx', 'a list serves as a table'


class Upper:
    def __getitem__(self, key):
        if key == 98:
            raise KeyError('b')
        return chr(key).upper()


assert 'abc'.translate(Upper()) == 'AbC', 'an object with __getitem__ serves as a table'

try:
    'abc'.translate({97: 1.5})
    assert False, 'a float value should raise'
except TypeError as e:
    assert str(e) == 'character mapping must return integer, None or str', str(e)
try:
    'abc'.translate({97: 0x110000})
    assert False, 'a value out of range should raise'
except ValueError as e:
    assert str(e) == 'character mapping must be in range(0x110000)', str(e)
try:
    'ab'.translate({97: 2**70})
    assert False, 'a large int should raise'
except ValueError as e:
    assert str(e) == 'character mapping must be in range(0x110000)', str(e)
try:
    'abc'.translate(None)
    assert False, 'None as a table should raise'
except TypeError as e:
    assert str(e) == "'NoneType' object is not subscriptable", str(e)


class Broken:
    def __getitem__(self, key):
        raise ValueError('broken')


try:
    'a'.translate(Broken())
    assert False, 'an error of the table should propagate'
except ValueError as e:
    assert str(e) == 'broken', str(e)

# === str.maketrans() ===
assert str.maketrans('ab', 'xy') == {97: 120, 98: 121}, 'two strings'
assert str.maketrans('ab', 'xy', 'c') == {97: 120, 98: 121, 99: None}, 'three strings'
assert str.maketrans({'a': 'b', 98: None}) == {97: 'b', 98: None}, 'a dict'
assert ''.maketrans('a', 'b') == {97: 98}, 'from an instance'
assert 'abc'.translate(str.maketrans('ab', 'xy', 'c')) == 'xy', 'maketrans then translate'
assert 'hello world'.translate(str.maketrans('', '', 'lo')) == 'he wrd', 'delete characters'

for args, kind, message in [
    (('ab', 'x'), ValueError, 'the first two maketrans arguments must have equal length'),
    (({'ab': 1},), ValueError, 'string keys in translatetable must be of length 1'),
    (({1.5: 1},), TypeError, 'keys in translate table mustbe strings or integers'),
    (({'a': 'b', 'cd': 1, 'e': 'f'},), ValueError, 'string keys in translatetable must be of length 1'),
    (({'a': [1], 2.5: 1, 'e': 'f'},), TypeError, 'keys in translate table mustbe strings or integers'),
    (('a',), TypeError, 'if you give only one argument to maketrans it must be a dict'),
    ((1, 'a'), TypeError, 'first maketrans argument must be a string if there is a second argument'),
    (('a', 1), TypeError, 'maketrans() argument 2 must be str, not int'),
    (('a', 'b', 1), TypeError, 'maketrans() argument 3 must be str, not int'),
    ((), TypeError, 'maketrans expected at least 1 argument, got 0'),
    (('a', 'b', 'c', 'd'), TypeError, 'maketrans expected at most 3 arguments, got 4'),
]:
    try:
        str.maketrans(*args)
        assert False, f'maketrans{args} should raise'
    except kind as e:
        assert str(e) == message, str(e)
