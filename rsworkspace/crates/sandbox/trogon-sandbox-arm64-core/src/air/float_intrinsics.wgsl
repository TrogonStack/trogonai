struct AirExactMagnitude {
    words: array<u32, 18>,
}

fn air_exact_shift_pair(low: u32, high: u32, shift: u32) -> AirExactMagnitude {
    var result: AirExactMagnitude;
    let index = shift >> 5u;
    let offset = shift & 31u;
    result.words[index] = low << offset;
    result.words[index + 1u] = high << offset;
    if offset != 0u {
        result.words[index + 1u] |= low >> (32u - offset);
        result.words[index + 2u] = high >> (32u - offset);
    }
    return result;
}

fn air_exact_compare(left: AirExactMagnitude, right: AirExactMagnitude) -> i32 {
    var a = left;
    var b = right;
    var index = 18u;
    loop {
        if index == 0u { break; }
        index -= 1u;
        if a.words[index] > b.words[index] { return 1; }
        if a.words[index] < b.words[index] { return -1; }
    }
    return 0;
}

fn air_exact_add(left: AirExactMagnitude, right: AirExactMagnitude) -> AirExactMagnitude {
    var a = left;
    var b = right;
    var result: AirExactMagnitude;
    var carry = 0u;
    for (var index = 0u; index < 18u; index += 1u) {
        let partial = a.words[index] + b.words[index];
        let overflow = partial < a.words[index];
        let total = partial + carry;
        carry = select(0u, 1u, overflow || total < partial);
        result.words[index] = total;
    }
    return result;
}

fn air_exact_subtract(left: AirExactMagnitude, right: AirExactMagnitude) -> AirExactMagnitude {
    var a = left;
    var b = right;
    var result: AirExactMagnitude;
    var borrow = 0u;
    for (var index = 0u; index < 18u; index += 1u) {
        let partial = a.words[index] - b.words[index];
        let underflow = a.words[index] < b.words[index];
        let difference = partial - borrow;
        borrow = select(0u, 1u, underflow || partial < borrow);
        result.words[index] = difference;
    }
    return result;
}

fn air_exact_bit(value: AirExactMagnitude, index: u32) -> u32 {
    var magnitude = value;
    return (magnitude.words[index >> 5u] >> (index & 31u)) & 1u;
}

fn air_exact_any_below(value: AirExactMagnitude, limit: u32) -> bool {
    var magnitude = value;
    let whole = limit >> 5u;
    for (var index = 0u; index < whole; index += 1u) {
        if magnitude.words[index] != 0u { return true; }
    }
    let remainder = limit & 31u;
    if remainder != 0u {
        return (magnitude.words[whole] & ((1u << remainder) - 1u)) != 0u;
    }
    return false;
}

fn air_exact_round(value: AirExactMagnitude, sign: u32) -> u32 {
    var magnitude = value;
    var top = 0u;
    var found = false;
    var index = 18u;
    loop {
        if index == 0u { break; }
        index -= 1u;
        let word = magnitude.words[index];
        if word != 0u {
            top = index * 32u + 31u - countLeadingZeros(word);
            found = true;
            break;
        }
    }
    if !found { return sign; }
    var shift = 149u;
    var exponent = 0u;
    if top >= 172u {
        shift = top - 23u;
        exponent = top - 171u;
    }
    let word_index = shift >> 5u;
    let offset = shift & 31u;
    var retained = magnitude.words[word_index] >> offset;
    if offset != 0u {
        if word_index + 1u < 18u {
            retained |= magnitude.words[word_index + 1u] << (32u - offset);
        }
    }
    let guard = air_exact_bit(magnitude, shift - 1u);
    let sticky = air_exact_any_below(magnitude, shift - 1u);
    if guard != 0u && (sticky || (retained & 1u) != 0u) {
        retained += 1u;
    }
    if exponent == 0u { return sign | retained; }
    if retained == 0x01000000u {
        retained >>= 1u;
        exponent += 1u;
    }
    if exponent >= 255u { return sign | 0x7f800000u; }
    return sign | (exponent << 23u) | (retained & 0x007fffffu);
}

fn air_exact_fma_f32(a: f32, b: f32, c: f32) -> f32 {
    let a_bits = bitcast<u32>(a);
    let b_bits = bitcast<u32>(b);
    let c_bits = bitcast<u32>(c);
    let a_abs = a_bits & 0x7fffffffu;
    let b_abs = b_bits & 0x7fffffffu;
    let c_abs = c_bits & 0x7fffffffu;
    let product_sign = (a_bits ^ b_bits) & 0x80000000u;
    let c_sign = c_bits & 0x80000000u;
    if a_abs > 0x7f800000u || b_abs > 0x7f800000u || c_abs > 0x7f800000u {
        return bitcast<f32>(0x7fc00000u | (a_bits & 0x80000000u));
    }
    if (a_abs == 0x7f800000u && b_abs == 0u) || (b_abs == 0x7f800000u && a_abs == 0u) {
        return bitcast<f32>(0x7fc00000u | (a_bits & 0x80000000u));
    }
    if a_abs == 0x7f800000u || b_abs == 0x7f800000u {
        if c_abs == 0x7f800000u && product_sign != c_sign {
            return bitcast<f32>(0x7fc00000u | (a_bits & 0x80000000u));
        }
        return bitcast<f32>(product_sign | 0x7f800000u);
    }
    if c_abs == 0x7f800000u { return bitcast<f32>(c_bits); }
    let a_exponent = a_abs >> 23u;
    let b_exponent = b_abs >> 23u;
    let c_exponent = c_abs >> 23u;
    let a_significand = (a_abs & 0x007fffffu) | select(0u, 0x00800000u, a_exponent != 0u);
    let b_significand = (b_abs & 0x007fffffu) | select(0u, 0x00800000u, b_exponent != 0u);
    let c_significand = (c_abs & 0x007fffffu) | select(0u, 0x00800000u, c_exponent != 0u);
    let a_low = a_significand & 0xffffu;
    let b_low = b_significand & 0xffffu;
    let a_high = a_significand >> 16u;
    let b_high = b_significand >> 16u;
    let low_product = a_low * b_low;
    let middle = (low_product >> 16u) + a_high * b_low + a_low * b_high;
    let low = (low_product & 0xffffu) | ((middle & 0xffffu) << 16u);
    let high = a_high * b_high + (middle >> 16u);
    let product_shift = max(a_exponent, 1u) + max(b_exponent, 1u) - 2u;
    let product = air_exact_shift_pair(low, high, product_shift);
    let addend = air_exact_shift_pair(c_significand, 0u, max(c_exponent, 1u) + 148u);
    if product_sign == c_sign {
        return bitcast<f32>(air_exact_round(air_exact_add(product, addend), product_sign));
    }
    let order = air_exact_compare(product, addend);
    if order == 0 { return bitcast<f32>(0u); }
    if order > 0 {
        return bitcast<f32>(air_exact_round(air_exact_subtract(product, addend), product_sign));
    }
    return bitcast<f32>(air_exact_round(air_exact_subtract(addend, product), c_sign));
}

fn air_exact_u32_to_f32(x: u32) -> f32 {
    if x == 0u { return bitcast<f32>(0u); }
    var top = 31u - countLeadingZeros(x);
    var retained = x;
    if top <= 23u {
        retained <<= 23u - top;
    } else {
        let shift = top - 23u;
        retained >>= shift;
        let remainder = x & ((1u << shift) - 1u);
        let halfway = 1u << (shift - 1u);
        if remainder > halfway || (remainder == halfway && (retained & 1u) != 0u) {
            retained += 1u;
        }
        if retained == 0x01000000u {
            retained >>= 1u;
            top += 1u;
        }
    }
    return bitcast<f32>(((top + 127u) << 23u) | (retained & 0x007fffffu));
}

fn air_exact_f32_to_u32(x: f32) -> u32 {
    let bits = bitcast<u32>(x);
    let magnitude = bits & 0x7fffffffu;
    if (bits & 0x80000000u) != 0u || magnitude > 0x7f800000u {
        return 0u;
    }
    let exponent = magnitude >> 23u;
    if exponent < 127u { return 0u; }
    if exponent >= 159u { return 0xffffffffu; }
    let significand = (magnitude & 0x007fffffu) | 0x00800000u;
    if exponent < 150u { return significand >> (150u - exponent); }
    return significand << (exponent - 150u);
}

fn air_fast_sqrt_f32(x: f32) -> f32 {
    let bits = bitcast<u32>(x);
    let magnitude = bits & 0x7fffffffu;
    if magnitude == 0u { return x; }
    if (bits & 0x80000000u) != 0u || magnitude > 0x7f800000u {
        return bitcast<f32>(0x7fc00000u | (bits & 0x80000000u));
    }
    if magnitude == 0x7f800000u { return x; }
    if magnitude < 0x00800000u { return bitcast<f32>(0u); }
    return x * inverseSqrt(x);
}

fn air_fast_order_key(bits: u32) -> u32 {
    if (bits & 0x80000000u) != 0u { return ~bits; }
    return bits ^ 0x80000000u;
}

fn air_fast_fmin_bits(x: u32, y: u32) -> u32 {
    let x_abs = x & 0x7fffffffu;
    let y_abs = y & 0x7fffffffu;
    if x_abs > 0x7f800000u {
        if y_abs > 0x7f800000u { return 0x7fc00000u | (x & 0x80000000u); }
        return y;
    }
    if y_abs > 0x7f800000u { return x; }
    if (x_abs | y_abs) == 0u { return x; }
    if air_fast_order_key(y) < air_fast_order_key(x) { return y; }
    return x;
}

fn air_fast_fmax_bits(x: u32, y: u32) -> u32 {
    let x_abs = x & 0x7fffffffu;
    let y_abs = y & 0x7fffffffu;
    if x_abs > 0x7f800000u {
        if y_abs > 0x7f800000u { return 0x7fc00000u | (x & 0x80000000u); }
        return y;
    }
    if y_abs > 0x7f800000u { return x; }
    if (x_abs | y_abs) == 0u { return x; }
    if air_fast_order_key(x) < air_fast_order_key(y) { return y; }
    return x;
}

fn air_fast_fmin_f32(x: f32, y: f32) -> f32 {
    return bitcast<f32>(air_fast_fmin_bits(bitcast<u32>(x), bitcast<u32>(y)));
}

fn air_fast_clamp_f32(x: f32, min_value: f32, max_value: f32) -> f32 {
    let lower = air_fast_fmax_bits(bitcast<u32>(x), bitcast<u32>(min_value));
    return bitcast<f32>(air_fast_fmin_bits(lower, bitcast<u32>(max_value)));
}

fn air_fast_cos_f32(x: f32) -> f32 {
    let bits = bitcast<u32>(x);
    let magnitude = bits & 0x7fffffffu;
    if magnitude >= 0x7f800000u {
        return bitcast<f32>(0x7fc00000u | (bits & 0x80000000u));
    }
    if magnitude > 0x40490fdau { return cos(x); }
    if magnitude <= 0x39800000u { return 1.0; }
    var y = bitcast<f32>(magnitude);
    let reflected = magnitude > 0x3fc90fdbu;
    if reflected { y = bitcast<f32>(0x40490fdbu) - y; }
    let t = y * y;
    var polynomial = bitcast<f32>(0xb493f27eu);
    polynomial = bitcast<f32>(0x37d00d01u) + t * polynomial;
    polynomial = bitcast<f32>(0xbab60b61u) + t * polynomial;
    polynomial = bitcast<f32>(0x3d2aaaabu) + t * polynomial;
    polynomial = bitcast<f32>(0xbf000000u) + t * polynomial;
    polynomial = 1.0 + t * polynomial;
    if reflected { return -polynomial; }
    return polynomial;
}
