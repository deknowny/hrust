//! Signatures of built-in methods and associated functions.
//!
//! Each line: `<kind> fn <name><generics>(<self>, <params>) -> <ret>`.
//! `kind` selects the receiver: `vec` = `Vec<T>`, `slice` = `[T]` (Vec, arrays,
//! slices, VecDeque), `map` = `HashMap<K, V>` / `BTreeMap<K, V>`, ... Single
//! uppercase letters are generic and fresh per call; `Pattern` is a string
//! pattern (char, &str or closure). The native implementing a method is keyed by
//! `kind.name` (see `vm::natives`).

pub const METHODS: &str = r#"
any fn clone(&self) -> Self
any fn to_owned(&self) -> Self
any fn to_string(&self) -> String
any fn eq(&self, o: &Self) -> bool
any fn ne(&self, o: &Self) -> bool
any fn lt(&self, o: &Self) -> bool
any fn le(&self, o: &Self) -> bool
any fn gt(&self, o: &Self) -> bool
any fn ge(&self, o: &Self) -> bool
any fn cmp(&self, o: &Self) -> Ordering
any fn partial_cmp(&self, o: &Self) -> Option<Ordering>
any fn max(self, o: Self) -> Self
any fn min(self, o: Self) -> Self
any fn clamp(self, lo: Self, hi: Self) -> Self
any fn borrow(&self) -> &Self
any fn as_ref(&self) -> &Self
int fn abs(self) -> Self
int fn pow(self, e: u32) -> Self
int fn checked_add(self, o: Self) -> Option<Self>
int fn checked_sub(self, o: Self) -> Option<Self>
int fn checked_mul(self, o: Self) -> Option<Self>
int fn checked_div(self, o: Self) -> Option<Self>
int fn checked_rem(self, o: Self) -> Option<Self>
int fn checked_pow(self, e: u32) -> Option<Self>
int fn checked_neg(self) -> Option<Self>
int fn checked_abs(self) -> Option<Self>
int fn wrapping_add(self, o: Self) -> Self
int fn wrapping_sub(self, o: Self) -> Self
int fn wrapping_mul(self, o: Self) -> Self
int fn wrapping_neg(self) -> Self
int fn wrapping_pow(self, e: u32) -> Self
int fn saturating_add(self, o: Self) -> Self
int fn saturating_sub(self, o: Self) -> Self
int fn saturating_mul(self, o: Self) -> Self
int fn saturating_pow(self, e: u32) -> Self
int fn overflowing_add(self, o: Self) -> (Self, bool)
int fn overflowing_sub(self, o: Self) -> (Self, bool)
int fn overflowing_mul(self, o: Self) -> (Self, bool)
int fn rem_euclid(self, o: Self) -> Self
int fn div_euclid(self, o: Self) -> Self
int fn signum(self) -> Self
int fn is_positive(self) -> bool
int fn is_negative(self) -> bool
int fn count_ones(self) -> u32
int fn count_zeros(self) -> u32
int fn leading_zeros(self) -> u32
int fn trailing_zeros(self) -> u32
int fn is_power_of_two(self) -> bool
int fn next_power_of_two(self) -> Self
int fn abs_diff(self, o: Self) -> Self
int fn unsigned_abs(self) -> Self
int fn isqrt(self) -> Self
int fn ilog2(self) -> u32
int fn ilog10(self) -> u32
int fn swap_bytes(self) -> Self
int fn reverse_bits(self) -> Self
int fn rotate_left(self, n: u32) -> Self
int fn rotate_right(self, n: u32) -> Self
float fn sqrt(self) -> Self
float fn cbrt(self) -> Self
float fn abs(self) -> Self
float fn powi(self, n: i32) -> Self
float fn powf(self, n: Self) -> Self
float fn floor(self) -> Self
float fn ceil(self) -> Self
float fn round(self) -> Self
float fn trunc(self) -> Self
float fn fract(self) -> Self
float fn exp(self) -> Self
float fn exp2(self) -> Self
float fn ln(self) -> Self
float fn log10(self) -> Self
float fn log2(self) -> Self
float fn log(self, b: Self) -> Self
float fn sin(self) -> Self
float fn cos(self) -> Self
float fn tan(self) -> Self
float fn asin(self) -> Self
float fn acos(self) -> Self
float fn atan(self) -> Self
float fn atan2(self, o: Self) -> Self
float fn sinh(self) -> Self
float fn cosh(self) -> Self
float fn tanh(self) -> Self
float fn hypot(self, o: Self) -> Self
float fn max(self, o: Self) -> Self
float fn min(self, o: Self) -> Self
float fn clamp(self, lo: Self, hi: Self) -> Self
float fn mul_add(self, a: Self, b: Self) -> Self
float fn recip(self) -> Self
float fn signum(self) -> Self
float fn to_degrees(self) -> Self
float fn to_radians(self) -> Self
float fn rem_euclid(self, o: Self) -> Self
float fn div_euclid(self, o: Self) -> Self
float fn is_nan(self) -> bool
float fn is_infinite(self) -> bool
float fn is_finite(self) -> bool
float fn is_sign_negative(self) -> bool
float fn is_sign_positive(self) -> bool
float fn total_cmp(&self, o: &Self) -> Ordering
float fn to_bits(self) -> u64
char fn is_alphabetic(self) -> bool
char fn is_numeric(self) -> bool
char fn is_alphanumeric(self) -> bool
char fn is_whitespace(self) -> bool
char fn is_uppercase(self) -> bool
char fn is_lowercase(self) -> bool
char fn is_control(self) -> bool
char fn is_ascii(&self) -> bool
char fn is_ascii_digit(&self) -> bool
char fn is_ascii_hexdigit(&self) -> bool
char fn is_ascii_alphabetic(&self) -> bool
char fn is_ascii_alphanumeric(&self) -> bool
char fn is_ascii_uppercase(&self) -> bool
char fn is_ascii_lowercase(&self) -> bool
char fn is_ascii_punctuation(&self) -> bool
char fn is_ascii_whitespace(&self) -> bool
char fn is_ascii_graphic(&self) -> bool
char fn is_ascii_control(&self) -> bool
char fn is_digit(self, r: u32) -> bool
char fn to_digit(self, r: u32) -> Option<u32>
char fn to_ascii_uppercase(&self) -> char
char fn to_ascii_lowercase(&self) -> char
char fn to_uppercase(self) -> Iter<char>
char fn to_lowercase(self) -> Iter<char>
char fn len_utf8(self) -> usize
char fn eq_ignore_ascii_case(&self, o: &char) -> bool
u8 fn is_ascii(&self) -> bool
u8 fn is_ascii_digit(&self) -> bool
u8 fn is_ascii_hexdigit(&self) -> bool
u8 fn is_ascii_alphabetic(&self) -> bool
u8 fn is_ascii_alphanumeric(&self) -> bool
u8 fn is_ascii_uppercase(&self) -> bool
u8 fn is_ascii_lowercase(&self) -> bool
u8 fn is_ascii_punctuation(&self) -> bool
u8 fn is_ascii_whitespace(&self) -> bool
u8 fn is_ascii_graphic(&self) -> bool
u8 fn is_ascii_control(&self) -> bool
u8 fn to_ascii_uppercase(&self) -> u8
u8 fn to_ascii_lowercase(&self) -> u8
u8 fn eq_ignore_ascii_case(&self, o: &u8) -> bool
bool fn then_some<T>(self, t: T) -> Option<T>
bool fn then<T>(self, f: impl FnOnce() -> T) -> Option<T>
str fn len(&self) -> usize
str fn is_empty(&self) -> bool
str fn chars(&self) -> Iter<char>
str fn char_indices(&self) -> Iter<(usize, char)>
str fn bytes(&self) -> Iter<u8>
str fn as_bytes(&self) -> &[u8]
str fn lines(&self) -> Iter<&str>
str fn split(&self, p: Pattern) -> Iter<&str>
str fn rsplit(&self, p: Pattern) -> Iter<&str>
str fn split_terminator(&self, p: Pattern) -> Iter<&str>
str fn splitn(&self, n: usize, p: Pattern) -> Iter<&str>
str fn rsplitn(&self, n: usize, p: Pattern) -> Iter<&str>
str fn split_inclusive(&self, p: Pattern) -> Iter<&str>
str fn split_whitespace(&self) -> Iter<&str>
str fn split_ascii_whitespace(&self) -> Iter<&str>
str fn split_once(&self, p: Pattern) -> Option<(&str, &str)>
str fn rsplit_once(&self, p: Pattern) -> Option<(&str, &str)>
str fn split_at(&self, i: usize) -> (&str, &str)
str fn matches(&self, p: Pattern) -> Iter<&str>
str fn trim(&self) -> &str
str fn trim_start(&self) -> &str
str fn trim_end(&self) -> &str
str fn trim_matches(&self, p: Pattern) -> &str
str fn trim_start_matches(&self, p: Pattern) -> &str
str fn trim_end_matches(&self, p: Pattern) -> &str
str fn strip_prefix(&self, p: Pattern) -> Option<&str>
str fn strip_suffix(&self, p: Pattern) -> Option<&str>
str fn starts_with(&self, p: Pattern) -> bool
str fn ends_with(&self, p: Pattern) -> bool
str fn contains(&self, p: Pattern) -> bool
str fn find(&self, p: Pattern) -> Option<usize>
str fn rfind(&self, p: Pattern) -> Option<usize>
str fn replace(&self, p: Pattern, to: &str) -> String
str fn replacen(&self, p: Pattern, to: &str, n: usize) -> String
str fn to_uppercase(&self) -> String
str fn to_lowercase(&self) -> String
str fn to_ascii_uppercase(&self) -> String
str fn to_ascii_lowercase(&self) -> String
str fn repeat(&self, n: usize) -> String
str fn is_char_boundary(&self, i: usize) -> bool
str fn eq_ignore_ascii_case(&self, o: &str) -> bool
str fn char_count(&self) -> usize
str fn get(&self, r: Range<usize>) -> Option<&str>
string fn push(&mut self, c: char)
string fn push_str(&mut self, s: &str)
string fn pop(&mut self) -> Option<char>
string fn insert(&mut self, i: usize, c: char)
string fn insert_str(&mut self, i: usize, s: &str)
string fn remove(&mut self, i: usize) -> char
string fn clear(&mut self)
string fn truncate(&mut self, n: usize)
string fn as_str(&self) -> &str
string fn as_mut_str(&mut self) -> &mut str
string fn capacity(&self) -> usize
string fn reserve(&mut self, n: usize)
string fn shrink_to_fit(&mut self)
string fn retain(&mut self, f: impl FnMut(char) -> bool)
string fn into_bytes(self) -> Vec<u8>
string fn split_off(&mut self, i: usize) -> String
string fn into_boxed_str(self) -> String
slice fn len(&self) -> usize
slice fn is_empty(&self) -> bool
slice fn iter(&self) -> Iter<&T>
slice fn iter_mut(&mut self) -> Iter<&mut T>
slice fn first(&self) -> Option<&T>
slice fn last(&self) -> Option<&T>
slice fn first_mut(&mut self) -> Option<&mut T>
slice fn last_mut(&mut self) -> Option<&mut T>
slice fn get(&self, i: usize) -> Option<&T>
slice fn get_mut(&mut self, i: usize) -> Option<&mut T>
slice fn contains(&self, x: &T) -> bool
slice fn starts_with(&self, x: &[T]) -> bool
slice fn ends_with(&self, x: &[T]) -> bool
slice fn sort(&mut self)
slice fn sort_unstable(&mut self)
slice fn sort_by(&mut self, f: impl FnMut(&T, &T) -> Ordering)
slice fn sort_unstable_by(&mut self, f: impl FnMut(&T, &T) -> Ordering)
slice fn sort_by_key<K>(&mut self, f: impl FnMut(&T) -> K)
slice fn sort_unstable_by_key<K>(&mut self, f: impl FnMut(&T) -> K)
slice fn sort_by_cached_key<K>(&mut self, f: impl FnMut(&T) -> K)
slice fn is_sorted(&self) -> bool
slice fn reverse(&mut self)
slice fn swap(&mut self, a: usize, b: usize)
slice fn fill(&mut self, x: T)
slice fn rotate_left(&mut self, n: usize)
slice fn rotate_right(&mut self, n: usize)
slice fn binary_search(&self, x: &T) -> Result<usize, usize>
slice fn to_vec(&self) -> Vec<T>
slice fn into_vec(self) -> Vec<T>
slice fn windows(&self, n: usize) -> Iter<&[T]>
slice fn chunks(&self, n: usize) -> Iter<&[T]>
slice fn chunks_exact(&self, n: usize) -> Iter<&[T]>
slice fn split_at(&self, i: usize) -> (&[T], &[T])
slice fn split_first(&self) -> Option<(&T, &[T])>
slice fn split_last(&self) -> Option<(&T, &[T])>
slice fn repeat(&self, n: usize) -> Vec<T>
slice fn into_iter(self) -> Iter<T>
slice fn as_slice(&self) -> &[T]
slice fn copy_from_slice(&mut self, s: &[T])
slice fn clone_from_slice(&mut self, s: &[T])
slice fn copy_within(&mut self, r: Range<usize>, dest: usize)
slice fn swap_with_slice(&mut self, o: &mut [T])
slice fn split_at_mut(&mut self, i: usize) -> (&mut [T], &mut [T])
slice fn split_first_mut(&mut self) -> Option<(&mut T, &mut [T])>
slice fn split_last_mut(&mut self) -> Option<(&mut T, &mut [T])>
slice fn chunks_mut(&mut self, n: usize) -> Iter<&mut [T]>
slice fn chunks_exact_mut(&mut self, n: usize) -> Iter<&mut [T]>
slice fn as_mut_slice(&mut self) -> &mut [T]
vec fn push(&mut self, x: T)
vec fn pop(&mut self) -> Option<T>
vec fn insert(&mut self, i: usize, x: T)
vec fn remove(&mut self, i: usize) -> T
vec fn swap_remove(&mut self, i: usize) -> T
vec fn clear(&mut self)
vec fn truncate(&mut self, n: usize)
vec fn extend_from_slice(&mut self, s: &[T])
vec fn append(&mut self, o: &mut Vec<T>)
vec fn dedup(&mut self)
vec fn dedup_by_key<K>(&mut self, f: impl FnMut(&mut T) -> K)
vec fn retain(&mut self, f: impl FnMut(&T) -> bool)
vec fn retain_mut(&mut self, f: impl FnMut(&mut T) -> bool)
vec fn resize(&mut self, n: usize, x: T)
vec fn capacity(&self) -> usize
vec fn reserve(&mut self, n: usize)
vec fn shrink_to_fit(&mut self)
vec fn split_off(&mut self, i: usize) -> Vec<T>
vec fn into_boxed_slice(self) -> Vec<T>
deque fn push_back(&mut self, x: T)
deque fn push_front(&mut self, x: T)
deque fn pop_back(&mut self) -> Option<T>
deque fn pop_front(&mut self) -> Option<T>
deque fn front(&self) -> Option<&T>
deque fn back(&self) -> Option<&T>
deque fn front_mut(&mut self) -> Option<&mut T>
deque fn back_mut(&mut self) -> Option<&mut T>
deque fn remove(&mut self, i: usize) -> Option<T>
deque fn insert(&mut self, i: usize, x: T)
deque fn clear(&mut self)
deque fn truncate(&mut self, n: usize)
deque fn retain(&mut self, f: impl FnMut(&T) -> bool)
deque fn make_contiguous(&mut self) -> &mut [T]
deque fn capacity(&self) -> usize
map fn insert(&mut self, k: K, v: V) -> Option<V>
map fn get(&self, k: &K) -> Option<&V>
map fn get_mut(&mut self, k: &K) -> Option<&mut V>
map fn get_key_value(&self, k: &K) -> Option<(&K, &V)>
map fn contains_key(&self, k: &K) -> bool
map fn remove(&mut self, k: &K) -> Option<V>
map fn remove_entry(&mut self, k: &K) -> Option<(K, V)>
map fn entry(&mut self, k: K) -> Entry<K, V>
map fn len(&self) -> usize
map fn is_empty(&self) -> bool
map fn keys(&self) -> Iter<&K>
map fn values(&self) -> Iter<&V>
map fn values_mut(&mut self) -> Iter<&mut V>
map fn into_keys(self) -> Iter<K>
map fn into_values(self) -> Iter<V>
map fn iter(&self) -> Iter<(&K, &V)>
map fn iter_mut(&mut self) -> Iter<(&K, &mut V)>
map fn into_iter(self) -> Iter<(K, V)>
map fn clear(&mut self)
map fn retain(&mut self, f: impl FnMut(&K, &mut V) -> bool)
map fn capacity(&self) -> usize
map fn reserve(&mut self, n: usize)
bmap fn first_key_value(&self) -> Option<(&K, &V)>
bmap fn last_key_value(&self) -> Option<(&K, &V)>
bmap fn pop_first(&mut self) -> Option<(K, V)>
bmap fn pop_last(&mut self) -> Option<(K, V)>
bmap fn range<R>(&self, r: R) -> Iter<(&K, &V)>
entry fn or_insert(self, v: V) -> &mut V
entry fn or_insert_with(self, f: impl FnOnce() -> V) -> &mut V
entry fn or_default(self) -> &mut V
entry fn and_modify(self, f: impl FnOnce(&mut V)) -> Entry<K, V>
entry fn key(&self) -> &K
set fn insert(&mut self, x: T) -> bool
set fn contains(&self, x: &T) -> bool
set fn remove(&mut self, x: &T) -> bool
set fn take(&mut self, x: &T) -> Option<T>
set fn get(&self, x: &T) -> Option<&T>
set fn len(&self) -> usize
set fn is_empty(&self) -> bool
set fn iter(&self) -> Iter<&T>
set fn into_iter(self) -> Iter<T>
set fn clear(&mut self)
set fn retain(&mut self, f: impl FnMut(&T) -> bool)
set fn union(&self, o: &Self) -> Iter<&T>
set fn intersection(&self, o: &Self) -> Iter<&T>
set fn difference(&self, o: &Self) -> Iter<&T>
set fn symmetric_difference(&self, o: &Self) -> Iter<&T>
set fn is_subset(&self, o: &Self) -> bool
set fn is_superset(&self, o: &Self) -> bool
set fn is_disjoint(&self, o: &Self) -> bool
set fn capacity(&self) -> usize
set fn reserve(&mut self, n: usize)
bset fn first(&self) -> Option<&T>
bset fn last(&self) -> Option<&T>
bset fn pop_first(&mut self) -> Option<T>
bset fn pop_last(&mut self) -> Option<T>
bset fn range<R>(&self, r: R) -> Iter<&T>
opt fn is_some(&self) -> bool
opt fn is_none(&self) -> bool
opt fn is_some_and(self, f: impl FnOnce(T) -> bool) -> bool
opt fn is_none_or(self, f: impl FnOnce(T) -> bool) -> bool
opt fn unwrap(self) -> T
opt fn expect(self, m: &str) -> T
opt fn unwrap_or(self, d: T) -> T
opt fn unwrap_or_else(self, f: impl FnOnce() -> T) -> T
opt fn unwrap_or_default(self) -> T
opt fn map<U>(self, f: impl FnOnce(T) -> U) -> Option<U>
opt fn map_or<U>(self, d: U, f: impl FnOnce(T) -> U) -> U
opt fn map_or_else<U>(self, d: impl FnOnce() -> U, f: impl FnOnce(T) -> U) -> U
opt fn and_then<U>(self, f: impl FnOnce(T) -> Option<U>) -> Option<U>
opt fn and<U>(self, o: Option<U>) -> Option<U>
opt fn or(self, o: Option<T>) -> Option<T>
opt fn or_else(self, f: impl FnOnce() -> Option<T>) -> Option<T>
opt fn xor(self, o: Option<T>) -> Option<T>
opt fn filter(self, f: impl FnOnce(&T) -> bool) -> Option<T>
opt fn ok_or<E>(self, e: E) -> Result<T, E>
opt fn ok_or_else<E>(self, f: impl FnOnce() -> E) -> Result<T, E>
opt fn take(&mut self) -> Option<T>
opt fn replace(&mut self, x: T) -> Option<T>
opt fn insert(&mut self, x: T) -> &mut T
opt fn get_or_insert(&mut self, x: T) -> &mut T
opt fn get_or_insert_with(&mut self, f: impl FnOnce() -> T) -> &mut T
opt fn as_ref(&self) -> Option<&T>
opt fn as_mut(&mut self) -> Option<&mut T>
opt fn as_deref(&self) -> Option<&T>
opt fn as_deref_mut(&mut self) -> Option<&mut T>
opt fn cloned(self) -> Option<T>
opt fn copied(self) -> Option<T>
opt fn iter(&self) -> Iter<&T>
opt fn into_iter(self) -> Iter<T>
opt fn zip<U>(self, o: Option<U>) -> Option<(T, U)>
opt fn inspect(self, f: impl FnOnce(&T)) -> Option<T>
opt fn unwrap_unchecked(self) -> T
res fn is_ok(&self) -> bool
res fn is_err(&self) -> bool
res fn is_ok_and(self, f: impl FnOnce(T) -> bool) -> bool
res fn is_err_and(self, f: impl FnOnce(E) -> bool) -> bool
res fn ok(self) -> Option<T>
res fn err(self) -> Option<E>
res fn unwrap(self) -> T
res fn expect(self, m: &str) -> T
res fn unwrap_err(self) -> E
res fn expect_err(self, m: &str) -> E
res fn unwrap_or(self, d: T) -> T
res fn unwrap_or_else(self, f: impl FnOnce(E) -> T) -> T
res fn unwrap_or_default(self) -> T
res fn map<U>(self, f: impl FnOnce(T) -> U) -> Result<U, E>
res fn map_err<F>(self, f: impl FnOnce(E) -> F) -> Result<T, F>
res fn map_or<U>(self, d: U, f: impl FnOnce(T) -> U) -> U
res fn and_then<U>(self, f: impl FnOnce(T) -> Result<U, E>) -> Result<U, E>
res fn or_else<F>(self, f: impl FnOnce(E) -> Result<T, F>) -> Result<T, F>
res fn as_ref(&self) -> Result<&T, &E>
res fn as_mut(&mut self) -> Result<&mut T, &mut E>
res fn iter(&self) -> Iter<&T>
res fn cloned(self) -> Result<T, E>
res fn copied(self) -> Result<T, E>
res fn inspect(self, f: impl FnOnce(&T)) -> Result<T, E>
res fn inspect_err(self, f: impl FnOnce(&E)) -> Result<T, E>
iter fn next(&mut self) -> Option<T>
iter fn next_back(&mut self) -> Option<T>
iter fn map<U>(self, f: impl FnMut(T) -> U) -> Iter<U>
iter fn filter(self, f: impl FnMut(&T) -> bool) -> Iter<T>
iter fn filter_map<U>(self, f: impl FnMut(T) -> Option<U>) -> Iter<U>
iter fn map_while<U>(self, f: impl FnMut(T) -> Option<U>) -> Iter<U>
iter fn enumerate(self) -> Iter<(usize, T)>
iter fn rev(self) -> Iter<T>
iter fn take(self, n: usize) -> Iter<T>
iter fn skip(self, n: usize) -> Iter<T>
iter fn step_by(self, n: usize) -> Iter<T>
iter fn take_while(self, f: impl FnMut(&T) -> bool) -> Iter<T>
iter fn skip_while(self, f: impl FnMut(&T) -> bool) -> Iter<T>
iter fn peekable(self) -> Iter<T>
iter fn peek(&mut self) -> Option<&T>
iter fn next_if(&mut self, f: impl FnOnce(&T) -> bool) -> Option<T>
iter fn cloned(self) -> Iter<T>
iter fn copied(self) -> Iter<T>
iter fn by_ref(&mut self) -> Iter<T>
iter fn fuse(self) -> Iter<T>
iter fn inspect(self, f: impl FnMut(&T)) -> Iter<T>
iter fn scan<S, U>(self, s: S, f: impl FnMut(&mut S, T) -> Option<U>) -> Iter<U>
iter fn count(self) -> usize
iter fn last(self) -> Option<T>
iter fn nth(&mut self, n: usize) -> Option<T>
iter fn min(self) -> Option<T>
iter fn max(self) -> Option<T>
iter fn min_by_key<K>(self, f: impl FnMut(&T) -> K) -> Option<T>
iter fn max_by_key<K>(self, f: impl FnMut(&T) -> K) -> Option<T>
iter fn min_by(self, f: impl FnMut(&T, &T) -> Ordering) -> Option<T>
iter fn max_by(self, f: impl FnMut(&T, &T) -> Ordering) -> Option<T>
iter fn fold<B>(self, init: B, f: impl FnMut(B, T) -> B) -> B
iter fn reduce(self, f: impl FnMut(T, T) -> T) -> Option<T>
iter fn any(&mut self, f: impl FnMut(T) -> bool) -> bool
iter fn all(&mut self, f: impl FnMut(T) -> bool) -> bool
iter fn find(&mut self, f: impl FnMut(&T) -> bool) -> Option<T>
iter fn find_map<U>(&mut self, f: impl FnMut(T) -> Option<U>) -> Option<U>
iter fn position(&mut self, f: impl FnMut(T) -> bool) -> Option<usize>
iter fn rposition(&mut self, f: impl FnMut(T) -> bool) -> Option<usize>
iter fn for_each(self, f: impl FnMut(T))
iter fn len(&self) -> usize
iter fn is_sorted(self) -> bool
iter fn partition(self, f: impl FnMut(&T) -> bool) -> (Vec<T>, Vec<T>)
iter fn into_iter(self) -> Iter<T>
iter fn iter(&self) -> Iter<T>
iter fn as_str(&self) -> &str
range fn contains(&self, x: &T) -> bool
range fn is_empty(&self) -> bool
ordering fn reverse(self) -> Ordering
ordering fn then(self, o: Ordering) -> Ordering
ordering fn then_with(self, f: impl FnOnce() -> Ordering) -> Ordering
ordering fn is_lt(self) -> bool
ordering fn is_le(self) -> bool
ordering fn is_gt(self) -> bool
ordering fn is_ge(self) -> bool
ordering fn is_eq(self) -> bool
ordering fn is_ne(self) -> bool
rc fn clone(&self) -> Rc<T>
weak fn upgrade(&self) -> Option<Rc<T>>
weak fn clone(&self) -> Weak<T>
weak fn strong_count(&self) -> usize
refcell fn borrow(&self) -> &T
refcell fn borrow_mut(&self) -> &mut T
refcell fn replace(&self, x: T) -> T
refcell fn into_inner(self) -> T
refcell fn swap(&self, o: &RefCell<T>)
cell fn get(&self) -> T
cell fn set(&self, x: T)
cell fn replace(&self, x: T) -> T
cell fn into_inner(self) -> T
mutex fn lock(&self) -> Result<&mut T, PoisonError>
mutex fn try_lock(&self) -> Result<&mut T, PoisonError>
mutex fn get_mut(&mut self) -> Result<&mut T, PoisonError>
mutex fn into_inner(self) -> Result<T, PoisonError>
mutex fn is_poisoned(&self) -> bool
rwlock fn read(&self) -> Result<&T, PoisonError>
rwlock fn write(&self) -> Result<&mut T, PoisonError>
rwlock fn into_inner(self) -> Result<T, PoisonError>
atomic fn load(&self, o: AtomicOrdering) -> T
atomic fn store(&self, v: T, o: AtomicOrdering)
atomic fn swap(&self, v: T, o: AtomicOrdering) -> T
atomic fn fetch_add(&self, v: T, o: AtomicOrdering) -> T
atomic fn fetch_sub(&self, v: T, o: AtomicOrdering) -> T
atomic fn fetch_max(&self, v: T, o: AtomicOrdering) -> T
atomic fn fetch_min(&self, v: T, o: AtomicOrdering) -> T
atomic fn compare_exchange(&self, cur: T, new: T, s: AtomicOrdering, f: AtomicOrdering) -> Result<T, T>
atomic fn into_inner(self) -> T
sender fn send(&self, v: T) -> Result<(), SendError<T>>
sender fn clone(&self) -> Sender<T>
receiver fn recv(&self) -> Result<T, RecvError>
receiver fn try_recv(&self) -> Result<T, TryRecvError>
receiver fn iter(&self) -> Iter<T>
receiver fn try_iter(&self) -> Iter<T>
receiver fn into_iter(self) -> Iter<T>
joinhandle fn join(self) -> Result<T, JoinError>
joinhandle fn is_finished(&self) -> bool
scope fn spawn<R>(&self, f: impl FnOnce() -> R) -> JoinHandle<R>
instant fn elapsed(&self) -> Duration
instant fn duration_since(&self, e: Instant) -> Duration
systemtime fn duration_since(&self, e: SystemTime) -> Result<Duration, SystemTimeError>
systemtime fn elapsed(&self) -> Result<Duration, SystemTimeError>
stdin fn read_line(&self, buf: &mut String) -> Result<usize, IoError>
stdin fn lines(self) -> Iter<Result<String, IoError>>
stdin fn lock(&self) -> Stdin
stdin fn read_to_string(&mut self, buf: &mut String) -> Result<usize, IoError>
stdout fn flush(&mut self) -> Result<(), IoError>
stdout fn lock(&self) -> Stdout
path fn join(&self, p: AsPath) -> PathBuf
path fn exists(&self) -> bool
path fn is_file(&self) -> bool
path fn is_dir(&self) -> bool
path fn is_symlink(&self) -> bool
path fn metadata(&self) -> Result<Metadata, IoError>
path fn read_dir(&self) -> Result<ReadDir, IoError>
path fn is_absolute(&self) -> bool
path fn is_relative(&self) -> bool
path fn has_root(&self) -> bool
path fn file_name(&self) -> Option<&OsStr>
path fn extension(&self) -> Option<&OsStr>
path fn file_stem(&self) -> Option<&OsStr>
path fn parent(&self) -> Option<&Path>
path fn display(&self) -> PathDisplay
path fn to_str(&self) -> Option<&str>
path fn to_string_lossy(&self) -> CowStr
path fn to_path_buf(&self) -> PathBuf
path fn as_os_str(&self) -> &OsStr
path fn starts_with(&self, p: AsPath) -> bool
path fn ends_with(&self, p: AsPath) -> bool
path fn strip_prefix(&self, p: AsPath) -> Result<&Path, StripPrefixError>
path fn with_extension(&self, e: AsOsStr) -> PathBuf
path fn with_file_name(&self, n: AsOsStr) -> PathBuf
pathbuf fn push(&mut self, p: AsPath)
pathbuf fn pop(&mut self) -> bool
pathbuf fn set_extension(&mut self, e: AsOsStr) -> bool
pathbuf fn set_file_name(&mut self, n: AsOsStr)
pathbuf fn as_path(&self) -> &Path
pathbuf fn into_os_string(self) -> OsString
osstr fn to_str(&self) -> Option<&str>
osstr fn to_string_lossy(&self) -> CowStr
osstr fn to_os_string(&self) -> OsString
osstr fn len(&self) -> usize
osstr fn is_empty(&self) -> bool
osstring fn into_string(self) -> Result<String, OsString>
osstring fn push(&mut self, s: AsOsStr)
osstring fn as_os_str(&self) -> &OsStr
cow fn into_owned(self) -> String
file fn read(&mut self, buf: &mut [u8]) -> Result<usize, IoError>
file fn read_to_string(&mut self, buf: &mut String) -> Result<usize, IoError>
file fn read_to_end(&mut self, buf: &mut Vec<u8>) -> Result<usize, IoError>
file fn write(&mut self, buf: &[u8]) -> Result<usize, IoError>
file fn write_all(&mut self, buf: &[u8]) -> Result<(), IoError>
file fn flush(&mut self) -> Result<(), IoError>
file fn metadata(&self) -> Result<Metadata, IoError>
file fn sync_all(&self) -> Result<(), IoError>
bufreader fn read(&mut self, buf: &mut [u8]) -> Result<usize, IoError>
bufreader fn read_to_string(&mut self, buf: &mut String) -> Result<usize, IoError>
bufreader fn read_to_end(&mut self, buf: &mut Vec<u8>) -> Result<usize, IoError>
bufreader fn read_line(&mut self, buf: &mut String) -> Result<usize, IoError>
bufreader fn lines(self) -> Iter<Result<String, IoError>>
direntry fn path(&self) -> PathBuf
direntry fn file_name(&self) -> OsString
direntry fn metadata(&self) -> Result<Metadata, IoError>
direntry fn file_type(&self) -> Result<FileType, IoError>
metadata fn is_dir(&self) -> bool
metadata fn is_file(&self) -> bool
metadata fn is_symlink(&self) -> bool
metadata fn len(&self) -> u64
metadata fn file_type(&self) -> FileType
filetype fn is_dir(&self) -> bool
filetype fn is_file(&self) -> bool
filetype fn is_symlink(&self) -> bool
duration fn as_secs(&self) -> u64
duration fn as_millis(&self) -> u64
duration fn as_micros(&self) -> u64
duration fn as_nanos(&self) -> u64
duration fn as_secs_f64(&self) -> f64
duration fn as_secs_f32(&self) -> f32
duration fn subsec_millis(&self) -> u32
duration fn subsec_micros(&self) -> u32
duration fn subsec_nanos(&self) -> u32
duration fn is_zero(&self) -> bool
duration fn checked_sub(&self, o: Duration) -> Option<Duration>
duration fn saturating_sub(&self, o: Duration) -> Duration
fmt fn write_str(&mut self, s: &str) -> Result<(), FmtError>
fmt fn alternate(&self) -> bool
"#;

/// Associated functions on built-in types: `<Type>::<name>`.
pub const ASSOC: &str = r#"
Vec fn new() -> Vec<T>
Vec fn with_capacity(n: usize) -> Vec<T>
String fn new() -> String
String fn with_capacity(n: usize) -> String
HashMap fn new() -> HashMap<K, V>
HashMap fn with_capacity(n: usize) -> HashMap<K, V>
HashSet fn new() -> HashSet<T>
HashSet fn with_capacity(n: usize) -> HashSet<T>
BTreeMap fn new() -> BTreeMap<K, V>
BTreeSet fn new() -> BTreeSet<T>
VecDeque fn new() -> VecDeque<T>
VecDeque fn with_capacity(n: usize) -> VecDeque<T>
char fn from_u32(u: u32) -> Option<char>
char fn from_digit(d: u32, r: u32) -> Option<char>
Rc fn new(x: T) -> Rc<T>
Rc fn clone(x: &Rc<T>) -> Rc<T>
Rc fn strong_count(x: &Rc<T>) -> usize
Rc fn weak_count(x: &Rc<T>) -> usize
Rc fn downgrade(x: &Rc<T>) -> Weak<T>
Rc fn ptr_eq(a: &Rc<T>, b: &Rc<T>) -> bool
Rc fn try_unwrap(x: Rc<T>) -> Result<T, Rc<T>>
Weak fn new() -> Weak<T>
RefCell fn new(x: T) -> RefCell<T>
Arc fn new(x: T) -> Rc<T>
Arc fn clone(x: &Rc<T>) -> Rc<T>
Arc fn strong_count(x: &Rc<T>) -> usize
Arc fn ptr_eq(a: &Rc<T>, b: &Rc<T>) -> bool
Arc fn try_unwrap(x: Rc<T>) -> Result<T, Rc<T>>
Mutex fn new(x: T) -> Mutex<T>
RwLock fn new(x: T) -> RwLock<T>
AtomicUsize fn new(x: usize) -> Atomic<usize>
AtomicIsize fn new(x: isize) -> Atomic<isize>
AtomicU64 fn new(x: u64) -> Atomic<u64>
AtomicI64 fn new(x: i64) -> Atomic<i64>
AtomicU32 fn new(x: u32) -> Atomic<u32>
AtomicI32 fn new(x: i32) -> Atomic<i32>
AtomicBool fn new(x: bool) -> Atomic<bool>
Duration fn from_secs(s: u64) -> Duration
Duration fn from_millis(s: u64) -> Duration
Duration fn from_micros(s: u64) -> Duration
Duration fn from_nanos(s: u64) -> Duration
Duration fn from_secs_f64(s: f64) -> Duration
Duration fn new(s: u64, n: u32) -> Duration
Cell fn new(x: T) -> Cell<T>
Path fn new(s: AsOsStr) -> &Path
PathBuf fn new() -> PathBuf
OsStr fn new(s: AsOsStr) -> &OsStr
OsString fn new() -> OsString
File fn open(p: AsPath) -> Result<File, IoError>
File fn create(p: AsPath) -> Result<File, IoError>
BufReader fn new(f: File) -> BufReader<File>
"#;
