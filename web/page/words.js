// What the clock says, in each of its languages. Days and months are the browser's own (Intl).
'use strict';

/** The weathers there are words for, in the order the languages below list them. */
const SKIES = ['clear', 'fair', 'partly', 'cloudy', 'fog', 'drizzle', 'lightrain', 'rain', 'heavyrain', 'freezing', 'snow', 'showers', 'snowshowers', 'thunder', 'hail', 'dust'];

const WARNING_LEVELS = ['yellow', 'orange', 'red'];

/** prayers: as PRAYER_NAMES. compass: from the north, by 45 degrees. levels: as WARNING_LEVELS. */
const WORDS = {
  en: {
    locale: 'en-GB',
    prayers: 'Fajr|Sunrise|Dhuhr|Asr|Maghrib|Isha',
    skies: 'Clear|Mostly clear|Partly cloudy|Cloudy|Fog|Drizzle|Light rain|Rain|Heavy rain|Freezing rain|Snow|Showers|Snow showers|Thunderstorm|Thunderstorm with hail|Dust',
    levels: 'Yellow warning|Orange warning|Red warning',
    compass: 'N|NE|E|SE|S|SW|W|NW',
    high: 'High', low: 'Low', humidity: 'Humidity', wind: 'Wind', left: '{prayer} in {time}', from: 'from', until: 'until', unknown: 'No town called “{name}” was found',
  },
  ar: {
    locale: 'ar',
    prayers: 'الفجر|الشروق|الظهر|العصر|المغرب|العشاء',
    skies: 'صحو|صحو غالباً|غائم جزئياً|غائم|ضباب|رذاذ|أمطار خفيفة|أمطار متوسطة|أمطار غزيرة|أمطار متجمدة|ثلوج|زخات مطر|زخات ثلج|عاصفة رعدية|عاصفة رعدية مع برد|غبار',
    levels: 'الإنذار أصفر|الإنذار برتقالي|الإنذار أحمر',
    compass: 'شمالي|شمالي شرقي|شرقي|جنوبي شرقي|جنوبي|جنوبي غربي|غربي|شمالي غربي',
    high: 'العظمى', low: 'الصغرى', humidity: 'الرطوبة', wind: 'الرياح', left: '{prayer} بعد {time}', from: 'من', until: 'حتى', unknown: 'لم توجد مدينة باسم «{name}»',
  },
  de: {
    locale: 'de',
    prayers: 'Fadschr|Sonnenaufgang|Dhuhr|Asr|Maghrib|Ischa',
    skies: 'Klar|Meist klar|Teils bewölkt|Bewölkt|Nebel|Niesel|Leichter Regen|Regen|Starker Regen|Gefrierender Regen|Schnee|Schauer|Schneeschauer|Gewitter|Gewitter mit Hagel|Staub',
    levels: 'Gelbe Warnung|Orange Warnung|Rote Warnung',
    compass: 'N|NO|O|SO|S|SW|W|NW',
    high: 'Max.', low: 'Min.', humidity: 'Feuchte', wind: 'Wind', left: '{prayer} in {time}', from: 'von', until: 'bis', unknown: 'Kein Ort namens „{name}“ gefunden',
  },
  es: {
    locale: 'es',
    prayers: 'Fajr|Amanecer|Dhuhr|Asr|Maghrib|Isha',
    skies: 'Despejado|Mayormente despejado|Parcialmente nublado|Nublado|Niebla|Llovizna|Lluvia ligera|Lluvia|Lluvia fuerte|Lluvia helada|Nieve|Chubascos|Chubascos de nieve|Tormenta|Tormenta con granizo|Polvo',
    levels: 'Aviso amarillo|Aviso naranja|Aviso rojo',
    compass: 'N|NE|E|SE|S|SO|O|NO',
    high: 'Máx.', low: 'Mín.', humidity: 'Humedad', wind: 'Viento', left: '{prayer} en {time}', from: 'desde', until: 'hasta', unknown: 'No se encontró ninguna ciudad llamada «{name}»',
  },
  fr: {
    locale: 'fr',
    prayers: 'Fajr|Lever du soleil|Dhuhr|Asr|Maghrib|Isha',
    skies: 'Dégagé|Plutôt dégagé|Partiellement nuageux|Nuageux|Brouillard|Bruine|Pluie faible|Pluie|Forte pluie|Pluie verglaçante|Neige|Averses|Averses de neige|Orage|Orage avec grêle|Poussière',
    levels: 'Vigilance jaune|Vigilance orange|Vigilance rouge',
    compass: 'N|NE|E|SE|S|SO|O|NO',
    high: 'Max.', low: 'Min.', humidity: 'Humidité', wind: 'Vent', left: '{prayer} dans {time}', from: 'de', until: 'jusqu’à', unknown: 'Aucune ville nommée « {name} » n’a été trouvée',
  },
  pt: {
    locale: 'pt-BR',
    prayers: 'Fajr|Nascer do sol|Dhuhr|Asr|Maghrib|Isha',
    skies: 'Céu limpo|Quase limpo|Parcialmente nublado|Nublado|Neblina|Garoa|Chuva fraca|Chuva|Chuva forte|Chuva congelante|Neve|Pancadas de chuva|Pancadas de neve|Trovoada|Trovoada com granizo|Poeira',
    levels: 'Aviso amarelo|Aviso laranja|Aviso vermelho',
    compass: 'N|NE|L|SE|S|SO|O|NO',
    high: 'Máx.', low: 'Mín.', humidity: 'Umidade', wind: 'Vento', left: '{prayer} em {time}', from: 'de', until: 'até', unknown: 'Nenhuma cidade chamada “{name}” foi encontrada',
  },
  tr: {
    locale: 'tr',
    prayers: 'İmsak|Güneş|Öğle|İkindi|Akşam|Yatsı',
    skies: 'Açık|Az bulutlu|Parçalı bulutlu|Bulutlu|Sis|Çisenti|Hafif yağmur|Yağmur|Şiddetli yağmur|Dondurucu yağmur|Kar|Sağanak|Kar sağanağı|Gök gürültülü fırtına|Dolulu fırtına|Toz',
    levels: 'Sarı uyarı|Turuncu uyarı|Kırmızı uyarı',
    compass: 'K|KD|D|GD|G|GB|B|KB',
    high: 'En yüksek', low: 'En düşük', humidity: 'Nem', wind: 'Rüzgâr', left: '{prayer}: {time} sonra', from: 'başlangıç', until: 'bitiş', unknown: '“{name}” adlı bir şehir bulunamadı',
  },
  id: {
    locale: 'id',
    prayers: 'Subuh|Terbit|Zuhur|Asar|Magrib|Isya',
    skies: 'Cerah|Cerah berawan|Berawan sebagian|Berawan|Kabut|Gerimis|Hujan ringan|Hujan|Hujan lebat|Hujan beku|Salju|Hujan lokal|Hujan salju lokal|Badai petir|Badai petir dan hujan es|Debu',
    levels: 'Peringatan kuning|Peringatan oranye|Peringatan merah',
    compass: 'U|TL|T|TG|S|BD|B|BL',
    high: 'Tertinggi', low: 'Terendah', humidity: 'Kelembapan', wind: 'Angin', left: '{prayer} dalam {time}', from: 'dari', until: 'sampai', unknown: 'Kota bernama “{name}” tidak ditemukan',
  },
};
for (const words of Object.values(WORDS)) for (const list of ['prayers', 'skies', 'compass', 'levels']) words[list] = words[list].split('|');

const ARABIC = {
  months: 'يناير|فبراير|مارس|أبريل|مايو|يونيو|يوليو|أغسطس|سبتمبر|أكتوبر|نوفمبر|ديسمبر'.split('|'),
  hijri: 'محرم|صفر|ربيع الأول|ربيع الآخر|جمادى الأولى|جمادى الآخرة|رجب|شعبان|رمضان|شوال|ذو القعدة|ذو الحجة'.split('|'),
  days: 'الأحد|الإثنين|الثلاثاء|الأربعاء|الخميس|الجمعة|السبت'.split('|'),
  // One, two, three to ten, more.
  counted: { day: 'يوم|يومان|أيام|يوماً'.split('|'), hour: 'ساعة|ساعتان|ساعات|ساعة'.split('|'), minute: 'دقيقة|دقيقتان|دقائق|دقيقة'.split('|') },
};

const Say = (() => {
  const kept = new Map();
  const once = (key, build) => kept.get(key) ?? kept.set(key, build()).get(key);
  const format = (locale, options) => once(`${locale}${JSON.stringify(options)}`, () => new Intl.DateTimeFormat(locale, options));

  /** Digits as the language or the setting has them. */
  function digits(text, arabic) {
    return arabic ? String(text).replace(/\d/g, d => '٠١٢٣٤٥٦٧٨٩'[d]) : String(text);
  }

  /** The letters of the wind's directions in English, as the language has them. */
  function compass(text, language) {
    const [from, to] = [WORDS.en.compass, WORDS[language].compass];
    if (language === 'ar' || language === 'en') return text;
    return text.replace(/\b[NESW]{1,3}\b/g, way => to[from.indexOf(way)] ?? [...way].map(one => to[from.indexOf(one)]).join(''));
  }

  /** "7 hours, 45 minutes" */
  function duration(minutes, language) {
    const parts = { days: Math.floor(minutes / 1440), hours: Math.floor((minutes % 1440) / 60), minutes: minutes % 60 };
    if (language !== 'ar') {
      if (!minutes) parts.minutes = 1;
      const shown = Object.fromEntries(Object.entries(parts).filter(([, n]) => n));
      return new Intl.DurationFormat(WORDS[language].locale, { style: 'long' }).format(shown);
    }
    const said = [['day', parts.days], ['hour', parts.hours], ['minute', parts.minutes]].filter(([, n]) => n).map(([unit, n]) => {
      const [one, two, few, many] = ARABIC.counted[unit];
      return n === 1 ? one : n === 2 ? two : `${n} ${n <= 10 ? few : many}`;
    });
    return said.join(' و') || 'أقل من دقيقة';
  }

  /** A date in parts: [text, how strong it is said]. `noon`: the day's noon, UTC (ms). */
  function date(noon, language, style, year) {
    const when = new Date(noon);
    const [y, m, d] = [when.getUTCFullYear(), when.getUTCMonth() + 1, when.getUTCDate()];
    const two = n => String(n).padStart(2, '0');
    const numbers = { dmy: `${two(d)}/${two(m)}`, mdy: `${two(m)}/${two(d)}`, iso: `${two(m)}-${two(d)}` }[style];
    if (numbers) return [[!year ? numbers : style === 'iso' ? `${y}-${numbers}` : `${numbers}/${y}`, 1]];
    if (language === 'ar') return [[`${d}`, 1], [` ${ARABIC.months[m - 1]}`, 0.8], ...(year ? [[` ${y}`, 0.6]] : [])];
    const locale = language === 'en' && style === 'monthfirst' ? 'en-US' : WORDS[language].locale;
    const parts = format(locale, { day: 'numeric', month: 'long', ...(year ? { year: 'numeric' } : {}), timeZone: 'UTC' }).formatToParts(when);
    return parts.map(({ type, value }) => [value, type === 'day' ? 1 : type === 'year' ? 0.6 : 0.8]);
  }

  function hijri({ day, month, year }, language, withYear) {
    if (language === 'ar') return [[`${day}`, 1], [` ${ARABIC.hijri[month - 1]}`, 0.8], ...(withYear ? [[` ${year}هـ`, 0.6]] : [])];
    // Any day of that month will do for its name.
    const name = once(`${language} hijri ${month}`, () => {
      const names = format(`${WORDS[language].locale}-u-ca-islamic-umalqura`, { month: 'long', timeZone: 'UTC' });
      for (let at = 20500; ; at += 25) if (Prayer.hijri(at).month === month) return names.formatToParts(at * 86400e3).find(({ type }) => type === 'month').value;
    });
    return [[`${day}`, 1], [` ${name}`, 0.8], ...(withYear ? [[` ${year} AH`, 0.6]] : [])];
  }

  const weekday = (noon, language) => (language === 'ar' ? ARABIC.days[new Date(noon).getUTCDay()]
    : format(WORDS[language].locale, { weekday: 'long', timeZone: 'UTC' }).format(noon).replace(/^./u, first => first.toLocaleUpperCase(WORDS[language].locale)));

  /** An hour and a minute; `half` is the mark for the half of the day, '' where there is none. */
  function time(hours, minutes, language, { twelve, half = true, pad = true }) {
    const shown = twelve ? hours % 12 || 12 : hours;
    return {
      hours: pad ? String(shown).padStart(2, '0') : String(shown),
      minutes: String(minutes).padStart(2, '0'),
      half: !twelve || !half ? '' : language === 'ar' ? (hours < 12 ? 'ص' : 'م') : hours < 12 ? 'AM' : 'PM',
    };
  }

  return { digits, compass, duration, date, hijri, weekday, time };
})();
