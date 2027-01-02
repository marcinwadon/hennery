# Zadania w Hennery — specyfikacja biznesowa i domenowa

**Rewizja 4 — tickety, kryteria akceptacji i organizacja pracy w projekcie.** Zakres zaakceptowany do implementacji, 16 grudnia 2026. **Odbiorcy:** właściciel produktu oraz osoby przygotowujące design domeny, interakcji i architektury.

## 1. Obietnica produktu

Operator zleca wynik w wybranym hacie. Od chwili potwierdzenia przyjęcia Hennery odpowiada za prowadzenie sprawy do uzyskania wyniku, jawnej decyzji o zakończeniu albo wskazania konkretnej przeszkody. Operator może zamknąć aplikację, zmienić sesję lub ominąć powiadomienie. Po powrocie potrafi ustalić, co wykonano, na co praca czeka, kto ma następny ruch i gdzie jest wynik.

Funkcja należy do standardowej instalacji. Do skorzystania z niej wystarcza skonfigurowany hat i zgodny wykonawca. Prywatny Work MCP, stały Asystent, repozytorium Git i konto w zewnętrznym trackerze są opcjonalne. Zadaniem może być przygotowanie dokumentu, analiza danych, naprawa błędu, koordynacja kilku zmian lub oczekiwanie na wynik procesu.

Zamknięcie interfejsu pozwala dalej prowadzić zadanie, jeśli usługi potrzebne do obserwacji i wykonania są dostępne. Gdy cała instalacja jest wyłączona, zobowiązanie pozostaje zapisane. Po powrocie Hennery pokazuje przegapiony termin, czas ostatniej obserwacji i podejmuje aktualny następny ruch. Przy niedostępnym samym wykonawcy obserwacja może trwać, o ile jej źródło jest osiągalne.

Natywne prowadzenie zadań jest częścią zakresu produktu opisanego w [specyfikacji nadrzędnej, §1.2](2026-09-25-hennery-architecture-design.md). Każda instalacja zarządza własnymi projektami i regułami w ramach swoich hatów.

Operator może także powierzyć Hennery odnajdywanie pracy w określonym projekcie. Po włączeniu reguły produkt odpowiada za wykrycie kwalifikujących się obiektów w granicach widoczności źródła, powiązanie ich z zadaniami oraz rozliczenie luk w obserwacji. Awaria wykrywania jest widoczna również wtedy, gdy żadna karta jeszcze nie powstała.

## 2. Pojęcia i odpowiedzialność

| Pojęcie | Znaczenie |
|---|---|
| Zadanie | Trwałe zobowiązanie w jednym hacie, z identyfikatorem, oryginalnym poleceniem, aktualnym zakresem, kryterium ukończenia i historią. |
| Etap pracy | Merytoryczny opis tego, co się dzieje, np. zbieranie danych lub konsultacja. Wynika z zadania. Etapy mogą się powtarzać i różnić między zadaniami. |
| Próba wykonania | Odcinek pracy powierzony wykonawcy. Wiadomo, jaka sesja przejęła pracę, co zastała, co zrobiła i jak zakończyła próbę. |
| Następny ruch | Działanie potrzebne do postępu, podmiot odpowiedzialny i warunek uruchomienia. Dla oczekiwania obejmuje też sposób i termin ponownego sprawdzenia. |
| Zapis postępu | Potwierdzone wyniki częściowe, decyzje, lokalizacja pracy, nierozstrzygnięte sprawy i punkt podjęcia pracy. Musi wystarczyć następnej sesji. |
| Dowód wyniku | Dostępny operatorowi rezultat albo obserwacja potwierdzająca kryterium ukończenia, np. gotowy plik, zweryfikowane dane lub stan powiązanych zmian. |

Operator określa cel, zakres upoważnienia i priorytet. Hennery pilnuje przydziału, czasu, ciągłości i widoczności. Wykonawca podejmuje decyzje merytoryczne w powierzonym zakresie. Integracja udostępnia obserwacje ze swojego systemu. Deterministyczna ma być odpowiedzialność za następny ruch. Czas otrzymania zewnętrznej odpowiedzi i poprawność oceny wykonawcy mogą pozostać niepewne i muszą być tak prezentowane.

### Ticket jako jednostka planowania

Każde zadanie opisane w tej specyfikacji ma postać ticketu. Operator może utworzyć go bez aktywnej sesji. Na tablicy, w rozmowie i w narzędziach wykonawcy ten sam identyfikator prowadzi do tej samej karty.

| Element karty | Reguła domenowa |
|---|---|
| Tytuł i opis | Tytuł identyfikuje oczekiwany wynik na liście. Edytowalny opis zawiera kontekst i zakres. Przy utworzeniu z rozmowy karta zachowuje także oryginalne polecenie. |
| Kryteria akceptacji | Osobne, edytowalne warunki z możliwością wskazania dowodu lub jawnie zaakceptowanego odstępstwa dla każdego z nich. Szybkie zapisanie pomysłu wymaga tytułu. Przed przydziałem wykonania trzeba określić oczekiwany wynik i przynajmniej jedno sprawdzalne kryterium. Brak danych ma widoczny następny ruch. |
| Lista kroków | Opcjonalna checklista do prowadzenia pracy w ramach ticketu. Operator i uprawniony wykonawca mogą ją uzupełniać i odhaczać. Kolejna próba widzi wykonane punkty. Odhaczenie ostatniego kroku nie stanowi dowodu spełnienia kryteriów. |
| Podzadania | Każde podzadanie jest pełnym ticketem z własnym ID, opisem, kryteriami, stanem i historią prób. Ma najwyżej jednego rodzica w tym samym projekcie i hacie. Przypisanie rodzica nie może utworzyć cyklu. Karta rodzica pokazuje postęp części i prowadzi do dzieci, a karta dziecka prowadzi do rodzica. Zależności między samodzielnymi zleceniami opisuje §6. |
| Etykiety | Ticket może mieć kilka etykiet. Uprawnieni uczestnicy przypisują, tworzą i usuwają etykiety w projekcie. Ta sama etykieta pozwala odszukać powiązane prace na liście. Zmiana nazwy aktualizuje widok wszystkich przypisań. |
| Milestone | Opcjonalny kamień milowy projektu grupuje tickety wokół wspólnego celu. Ticket może należeć do jednego milestone’u naraz. Operator może przypisać lub przenieść ticket i zobaczyć listę oraz postęp prac dla wybranego milestone’u. Każdy ticket, także dziecko, jest liczony raz według jego własnego przypisania. |

**Lista i karta.** Domyślne wejście do Work otwiera listę wszystkich bieżących ticketów w wybranym hacie. Operator może wyszukiwać po tytule, ID i opisie, filtrować po projekcie, stanie, etykiecie, milestone lub potrzebie decyzji oraz dołączyć sprawy archiwalne. Z listy może utworzyć ticket lub otworzyć jego kartę. Gdy karta wymaga decyzji, pytanie i działanie są widoczne od razu. Opis, kryteria i dzieci są dostępne bez otwierania transkryptu.

**Dekompozycja przez wykonawcę.** Sesja może w tym samym zakresie dopisać kroki, utworzyć podzadanie lub powiązać już istniejącą pracę. Podzadanie gotowe do realizacji trafia do zwykłego mechanizmu przydziału. Samodzielne zlecenie rozszerzające upoważnienie jest rejestrowane jako propozycja wymagająca decyzji przed wykonaniem. Karta pokazuje autora zmiany. Ponowienie tej samej operacji zachowuje jedno dziecko. Edycja opisu lub kryteriów wpływająca na zakres podlega §3, a równoczesne zmiany nie mogą po cichu usuwać pracy drugiej osoby. Zamknięcie rodzica wymaga rozliczenia obowiązkowych dzieci oraz własnych kryteriów. Zmiana etykiety lub milestone’u sama nie zmienia uprawnień, priorytetu ani stanu wykonania.

## 3. Od polecenia do podjęcia pracy

1. Operator może zlecić pracę wprost z tablicy lub w rozmowie. Jednoznaczne polecenie wykonania pracy w ramach tego trybu tworzy zadanie. Dyskusję o pomyśle można jawnie przekształcić w zadanie. W przypadku niejasnej intencji operator może doprecyzować, czy chce uruchomić pracę.
2. Przyjęcie oznacza trwały zapis i zwrot odnośnika do karty. Powtórzenie tej samej operacji po zerwaniu połączenia zwraca istniejącą kartę. Świadome ponowne zlecenie podobnej pracy pozostaje możliwe.
3. Karta zachowuje polecenie źródłowe. Zmiany zakresu, kryteriów i priorytetu mają autora i historię. Jeśli brakuje informacji niezbędnej do rozpoczęcia, zadanie od razu pokazuje pytanie. Repozytorium i powiązania z zewnętrznymi systemami są wymagane wyłącznie tam, gdzie wymaga ich cel.
4. Gotowe zadania są podejmowane automatycznie zgodnie z priorytetem, dostępnymi zasobami hatu i zależnościami. Przy tym samym priorytecie domyślnie pierwszeństwo ma starsze gotowe zadanie. Operator widzi powód oczekiwania, również gdy nie ma zgodnego hosta lub wyczerpano limit równoległości.
5. Hennery wiąże próbę z wykonawcą i udostępnia mu tylko kontekst i uprawnienia właściwe dla zadania. Ten sam krok ma najwyżej jednego aktualnie upoważnionego wykonawcę. Niezależne części mogą być prowadzone równolegle, jeśli każda ma własnego właściciela, a sposób zebrania wyników jest jawny.

**Zmiana polecenia w toku.** Operator widzi, kiedy zmiana została zapisana i kiedy wykonawca ją uwzględnił. Zmiana celu, kryterium albo upoważnienia powoduje ponowną ocenę działań, pytań i dowodów, których dotyczy. Dotychczasowy rezultat pozostaje w historii. Zamknięcie wymaga potwierdzenia aktualnego zakresu. Ograniczenie uprawnień obowiązuje także trwającą próbę.

**Pilne zadania.** Priorytet określa kolejność następnego przydziału. Trwające próby zachowują przydział. Gdy wszystkie miejsca są zajęte, operator widzi przyczynę oczekiwania i może jawnie wstrzymać wybraną pracę. Pilne zadanie może ruszyć po potwierdzonym zwolnieniu zgodnego zasobu.

**Przyjęcie krótkiego zlecenia.** Operator może podać tylko polecenie albo link. Karta powstaje od razu. Wykonawca doprecyzowuje tytuł, opis i kryteria na podstawie polecenia, dostępnych danych źródłowych i kontekstu projektu. Zachowuje źródło i pierwotne polecenie; rozbieżność zmieniająca wynik lub upoważnienie wymaga decyzji operatora. Brak etykiety, milestone’u lub planu kroków nie blokuje startu.

### Przejęcie istniejącej pracy

Operator może wskazać obiekt odnośnikiem, z karty lub z bieżącej sesji i określić oczekiwany finisz. Obiektem może być PR, dokument w konsultacji lub zlecenie eksportu. Hennery ustala tożsamość obiektu w danym źródle i hacie, aktualny stan, ukończone etapy i znanego opiekuna. Jeśli istnieje zadanie prowadzące ten sam obiekt do tego samego wyniku, operator otrzymuje jego kartę. Jeśli istniejące zadanie wytworzyło obiekt, można dołączyć go do tego zadania. przy niejednoznacznym związku operator widzi dostępne powiązania i rozstrzyga przypisanie.

Wiele zadań może obserwować ten sam obiekt. Prawo do modyfikacji o pokrywającym się zakresie ma jeden opiekun. Przy wykryciu aktywnego zewnętrznego automatu karta wskazuje jego rolę i może obserwować wynik. Przejęcie wymaga jawnego przekazania oraz rozliczenia rozpoczętych działań zgodnie z §5. Gdy źródło nie pozwala potwierdzić wyłączności wymaganej do bezpiecznego wykonania kroku, karta wskazuje tę niepewność przed pierwszą zmianą.

### Reguła projektu i definicja wyniku

Operator włącza regułę dla określonego projektu w hacie. Reguła opisuje źródło, kryteria kwalifikacji, granicę czasową pierwszego przeglądu, oczekiwany wynik i zakres upoważnienia. Przy włączaniu operator widzi, czy obejmie ona już otwarte sprawy. Przykładowo może objąć własne PR-y gotowe do review w wybranych repozytoriach albo ukończone eksporty oczekujące na dostarczenie. Równoczesne zgłoszenie ręczne, sygnał integracji i przegląd okresowy prowadzą do tego samego powiązania. Wyłączona reguła przestaje przyjmować kolejne obiekty. Los już przyjętych zadań operator może zmienić na ich kartach.

Definicję wyniku i upoważnienia można zapisać do ponownego użycia. „Przygotuj do scalenia” wymaga potwierdzenia checków i akceptacji dla bieżącej wersji. „Doprowadź do scalenia” wymaga także potwierdzonego scalenia właściwej zmiany. „Przygotuj raport” kończy się udostępnieniem wyniku, a „dostarcz raport” wymaga potwierdzenia uzgodnionego sposobu dostarczenia. Karta pokazuje zastosowaną definicję, dozwolone działania zewnętrzne, używaną tożsamość i decyzje zastrzeżone dla operatora. Zmiana wzorca ma skutek dla kolejnych zleceń. Zmiana trwającego zadania podlega regułom zmiany zakresu z §3.

### Pokrycie obserwacji i rozliczanie sygnałów

Przy przejęciu i po zmianie dostępu Hennery sprawdza, które warunki potrafi zaobserwować i które działania może wykonać. Każde kryterium ma wiarygodne źródło potwierdzenia lub wskazaną osobę uprawnioną do decyzji. Jeśli integracja widzi CI, lecz nie widzi akceptacji, karta pokazuje ten brak przed zadeklarowaniem gotowości do scalenia. Potwierdzenie wysłania dokumentu może być dowodem dostarczenia tylko wtedy, gdy tak określono kryterium. wymagane potwierdzenie odbiorcy pozostaje osobnym warunkiem.

Reguła sprawdza źródło po przywróceniu działania i okresowo, także dla zmian, dla których integracja nie wysyła powiadomień. Operator widzi zakres i czas ostatniego udanego sprawdzenia oraz nierozliczone przerwy. Jeśli źródło nie pozwala odtworzyć pełnej historii, Hennery wskazuje zakres niepewności i następny krok.

Sygnał inicjuje ocenę stanu i zakresu. Karta zapisuje przyczynę oraz rozstrzygnięcie istotnej uwagi: wykonana poprawka, uwaga nieaktualna, potrzebne wyjaśnienie lub wymagana zgoda na rozszerzenie celu. Tożsamość autora i jego rola określają, jakie decyzje może podejmować. Sugestia recenzenta przebudowania produktu nie rozszerza automatycznie zlecenia naprawy błędu. Wielokrotne dostarczenie tej samej uwagi nie mnoży prób ani odpowiedzi.

## 4. Cykl życia widoczny dla operatora

| Stan | Co oznacza i co powoduje dalszy ruch |
|---|---|
| W kolejce | Zlecenie przyjęte. Hennery przydzieli pracę, kiedy spełnione będą warunki startu. |
| W pracy | Istnieje aktywna próba albo trwa jawnie oznaczone odzyskiwanie pracy. Karta wskazuje ostatnią potwierdzoną aktywność i aktualność obserwacji. |
| Czeka | Znany jest warunek niezależny od decyzji operatora. Hennery podejmie pracę po spełnieniu warunku lub ponowi obserwację w podanym terminie. |
| Potrzebuje Ciebie | Dalszy postęp wymaga odpowiedzi, wyboru, dostępu lub interwencji operatora. Karta zawiera konkretne pytanie albo czynność, kontekst i skutek decyzji. |
| Wstrzymane | Operator świadomie zatrzymał dalsze wykonanie. Wznowienie przez operatora powoduje ponowną ocenę aktualnego stanu. |
| Zakończone | Kryterium ukończenia zostało potwierdzone. Karta zawiera rezultat, dowód i podsumowanie istotnych odstępstw zaakceptowanych przez operatora. |
| Anulowane | Operator zakończył zobowiązanie przed osiągnięciem celu. Karta zachowuje częściowe rezultaty oraz informację o działaniach już rozpoczętych. |

Stan zadania i stan sesji są odrębne. Oczekiwanie na review, eksport lub termin może przebiegać przy wszystkich sesjach zaparkowanych. Zamknięcie rozmowy nie anuluje zobowiązania. Błąd wykonawcy kończy próbę. Zadanie pozostaje otwarte z zaplanowaną reakcją albo prośbą o interwencję.

Operator może zlecić jedną próbę na konkretnym zgłoszeniu bez włączania
autostartu projektu. Dyspozycja zachowuje wersję zgłoszenia i wskazuje próbę
po jej przydzieleniu. Obowiązują zależności, limit projektu i potwierdzona
dostępność hosta. Wyłączenie autostartu nie cofa ręcznej dyspozycji. Operator
może ją wycofać przez zatrzymanie zgłoszenia.

## 5. Kontynuacja, utrata kontekstu i przerwy

- Każde otwarte zadanie ma następny ruch. Hennery ponownie ocenia otwarte zadania po uruchomieniu, odzyskaniu łączności i okresowo. Przegapione powiadomienie może wydłużyć oczekiwanie do następnego sprawdzenia.
- Gdy sesja parkuje bez wyniku ani warunku oczekiwania, Hennery ustala stan wykonanej pracy. Wznawia sesję lub przekazuje zadanie nowej. Zachowuje dostęp do wyników częściowych, w tym pracy istniejącej wyłącznie na pierwotnym hoście. Jeżeli jest niedostępna, karta wyjaśnia, czego brakuje.
- Nowa sesja otrzymuje cel, aktualne kryteria, upoważnienie, ostatnie potwierdzone wyniki, lokalizacje artefaktów i powód wznowienia. Pełny transkrypt może pomóc w sprawach spornych. Rotacja sesji lub przepełnienie kontekstu nie wymaga od operatora powtórzenia polecenia.
- Gdy po restarcie nie wiadomo, czy działanie odniosło skutek, Hennery najpierw sprawdza jego rezultat. Dotyczy to również uruchomienia sesji i skutków zewnętrznych. Przy nierozstrzygalnym wyniku i ryzyku powielenia skutku zadanie prosi o decyzję. Spóźniony raport poprzedniej próby nie może nadpisać nowszej decyzji.
- Przejściowa awaria wyznacza następną próbę z odstępem. Powtarzające się niepowodzenie bez postępu ma limit. Po jego osiągnięciu operator dostaje jedną sprawę z historią prób i możliwą decyzją. Design określi wartości domyślne i sposób pokazywania terminów.
- Wstrzymanie i anulowanie blokują nowy przydział. Karta rozróżnia przyjęcie dyspozycji i potwierdzenie zatrzymania trwającej czynności. Pokazuje skutki już wykonane oraz zewnętrzne działania, których nie można cofnąć. Oba polecenia zachowują znaczenie po restarcie.

### Bezpieczne przejęcie i ponowienie

Utrata łączności z hostem może pozostawić na nim działającego wykonawcę z dostępem do zewnętrznej usługi. Zanim następca wykona czynność o możliwym wspólnym skutku, Hennery musi ustalić, że czynność zakończyła się, poprzedni wykonawca utracił możliwość jej wykonania albo powtórzenie tej samej operacji gwarantuje pojedynczy skutek. Potwierdzone wykonanie pozwala wykorzystać istniejący wynik. Potwierdzone niewykonanie pozwala ponowić czynność, gdy poprzednik już nie może jej wykonać. W pozostałych przypadkach wynik jest nierozstrzygnięty. Pusty odczyt z opóźnionego źródła, niedostępna usługa lub podobna nazwa pliku nie rozstrzygają losu konkretnej operacji. Karta wskazuje następne sprawdzenie lub decyzję operatora oraz ryzyko powtórzenia. Te same zasady obowiązują przy wstrzymaniu, anulowaniu i odebraniu upoważnienia.

### Granica automatycznej kontynuacji

Limit nieskutecznych prób obejmuje także cykle, w których poszczególne sesje kończą tury poprawnie, a zadanie po kolejnych poprawkach wraca do tej samej niespełnionej części kryterium. Zmiana sesji, etapu, restart lub sam raport aktywności nie odnawiają limitu. Po jego wyczerpaniu dalsze próby wymagają świadomej decyzji operatora. Jedna karta pokazuje historię cyklu, osiągnięte wyniki i podstawę ewentualnego wznowienia.

## 6. Oczekiwanie i zależności

System obsługuje odpowiedź operatora, nadejście terminu, zakończenie powiązanego zadania lub próby oraz warunek obserwowany przez integrację. Opis oczekiwania określa oczekiwany fakt, źródło obserwacji, ostatni wynik i następne sprawdzenie. Samo „czekam” nie uzasadnia zaparkowania zadania na czas nieokreślony.

Zewnętrzne zdarzenie wywołuje sprawdzenie aktualnego stanu. Powtórzone i spóźnione zdarzenia dotyczące tego samego faktu nie tworzą kolejnych prób. Niedostępne źródło oznacza brak aktualnych danych. Karta pokazuje czas ostatniej udanej obserwacji. Gdy źródło utraciło dostęp trwale, Hennery wskazuje potrzebną interwencję.

Zlecenie może mieć wiele rezultatów oraz zależności. Zakończenie jednej części aktualizuje postęp całości. Anulowana lub niespełniona zależność wymaga jawnego rozstrzygnięcia. System wykrywa cykliczne zależności i wskazuje konflikt operatorowi. Przykładowo poprawka CI może wrócić z etapu review do wykonania, a zlecenie obejmujące dwa PR-y kończy się dopiero po potwierdzeniu kryteriów obu. Te same reguły dotyczą raportu składanego z kilku źródeł.

**Części własne i wspólne zależności.** Zadanie ma właściciela zebrania i weryfikacji wyników oraz własny następny ruch, również po utracie sesji przygotowującej syntezę. Wstrzymanie lub anulowanie obejmuje pracę wykonywaną wyłącznie w ramach tego zlecenia. Samodzielne zadanie dostarczające dane innym zleceniom zachowuje własny cykl życia. Przy wznowieniu Hennery wykorzystuje nadal aktualne wyniki częściowe.

**Podstawa ukończenia.** W chwili zamykania zadania wszystkie wymagane dowody muszą wspólnie potwierdzać tę samą, aktualną wersję kryteriów. Każdy wskazuje konkretny rezultat i kryterium lub zaakceptowane przez operatora odstępstwo. Jeżeli w trakcie oceny zależność wróciła do poprawki lub zmieniono zakres, Hennery ponawia ocenę przed zamknięciem.

## 7. Widok operatora, decyzje i granice hatu

Tablica per hat pokazuje wszystkie zlecenia operatora w tym zakresie. Na liście można odnaleźć sprawy według stanu, etapu, priorytetu i potrzeby interwencji. Dla każdej otwartej karty widoczne są ostatni potwierdzony postęp, następny ruch, właściciel i termin albo warunek. Przy braku wiarygodnej obserwacji karta pokazuje niepewność. Widok „Potrzebuje Ciebie” zbiera sprawy wymagające decyzji w granicach posiadanego dostępu.

Szczegóły zawierają oryginalny cel, kryteria, powiązane prace i wyniki oraz chronologię istotnych zmian z przyczyną. Operator może odpowiedzieć, zmienić priorytet, doprecyzować zakres, wstrzymać, wznowić i anulować pracę. Odpowiedź jest przypisana do konkretnego aktualnego pytania. Druga odpowiedź na nieaktualne pytanie nie uruchamia kolejnej próby. Powiadomienie prowadzi do karty. Kartę i pytanie można odnaleźć także po utracie powiadomienia lub zamknięciu sesji.

Zadanie pozostaje przypisane do jednego hatu przez cały cykl. Sesje, integracje i artefakty podlegają jego uprawnieniom. Kolejne próby dziedziczą aktualny zakres upoważnienia. Odebranie dostępu uniemożliwia dalsze działania wymagające tego dostępu i ma widoczny skutek dla operatora. Odnośnik do zadania nie nadaje uprawnień. Historia, wyniki i usuwanie danych muszą respektować reguły retencji i usuwania danych hatu.

### Decyzje i uprawnienia w trakcie pracy

Pytanie wskazuje czynność i przesłanki decyzji, np. dokument oraz odbiorcę. Zmiana istotnej przesłanki unieważnia wcześniejsze pytanie dla tej czynności. Spóźniona odpowiedź trafia do historii. Wykonanie można wznowić dopiero po rozstrzygnięciu wszystkich blokad danego kroku i sprawdzeniu aktualnej dyspozycji operatora. Wstrzymanie i anulowanie mają pierwszeństwo przed automatycznym wznowieniem po odpowiedzi.

Cofnięcie dostępu do źródła blokuje dalsze pobieranie. Użycie wcześniej pobranej kopii zależy od aktualnego upoważnienia do przetwarzania i reguł hatu. Cofnięcie upoważnienia do eksportu blokuje rozpoczęcie eksportu również z gotowej kopii. Działania już rozpoczęte podlegają zasadom zatrzymania i rozliczenia skutku z §5. Po utracie dostępu do hatu ponowne otwarcie karty, historii, artefaktu lub starego odnośnika z powiadomienia wymaga aktualnych uprawnień. Dalsze powiadomienia z tego hatu nie ujawniają danych byłemu odbiorcy.

### Przegląd pracy i korekty po zakończeniu

Operator może sprawdzić istotne zmiany od swojego ostatniego przeglądu, w tym nowe wyniki, zakończenia, przeszkody i pytania. Odczytanie informacji jest oddzielne od decyzji lub akceptacji wyniku. Zamknięte sprawy można przenieść do archiwum i odnaleźć po tytule lub fragmencie polecenia w granicach dostępu i retencji. Archiwizacja porządkuje widok, zachowując historię i wynik.

Przed zamknięciem Hennery potwierdza dostępność rezultatu dla uprawnionego operatora i wskazuje warunki jego dalszej dostępności. Karta rozróżnia czasową niedostępność, stwierdzoną utratę i planowe wygaśnięcie. Zachowuje historyczną podstawę ukończenia oraz wskazuje możliwość odzyskania. Sama utrata dostępu do pliku nie uruchamia ponownie działań zewnętrznych. Gdy operator stwierdzi niespełnienie pierwotnego kryterium, może ponownie otworzyć tę samą sprawę z powodem i zachować poprzedni wynik. Rozszerzenie celu może zlecić jako osobne, powiązane zadanie.

## 8. Kryteria odbioru pełnego przepływu

Scenariusze dotyczą obserwowalnego zachowania produktu. Można je wykonać na nowej instalacji bez prywatnych usług autora.

| Scenariusz | Oczekiwany wynik |
|---|---|
| Operator zleca przygotowanie dokumentu z tablicy i inne zadanie z rozmowy. Potwierdzenie drugiego ginie. | Obie karty są widoczne. Ponowienie operacji zwraca drugą kartę. Przy wolnych zasobach oba zadania są podejmowane zgodnie z kolejką. |
| Kilkanaście zadań trafia do jednego hatu z limitem dwóch równoległych prób. | Operator widzi dwie aktywne próby i powody oczekiwania pozostałych. Zwolnienie zasobu uruchamia następne gotowe zadanie. |
| Wykonawca parkuje bez wyjaśnienia po wykonaniu części pracy. Następna sesja zaczyna z pustym kontekstem. | Hennery odzyskuje częściowy wynik, przypisuje kontynuację i zachowuje jedną kartę oraz historię obu prób. |
| Podczas aktualizacji produktu ginie sygnał zakończenia eksportu. Host wraca później. | Po ponownym sprawdzeniu warunku praca zostaje podjęta raz. Na karcie widać wynik eksportu i przyczynę kontynuacji. |
| Zadanie zadaje pytanie. Operator zamyka rozmowę, a potem odpowiada z tablicy. | Gdy odpowiedź usuwa ostatnią blokadę, praca rusza bez ręcznego uruchamiania sesji. |
| Dwie zależności kończą się w różnym czasie, jedna wymaga poprawki. | Karta pokazuje wynik każdej części i ponowne podjęcie poprawki. Całość kończy się dopiero po spełnieniu kryterium zbiorczego. |
| Akcja zewnętrzna mogła się udać tuż przed awarią. | Potwierdzenie skutku pozwala kontynuować bez powtórzenia akcji. Nierozstrzygalna sytuacja wymagająca decyzji jest widoczna operatorowi. |
| Ten sam błąd powtarza się bez postępu. | Automatyczne próby kończą się zgodnie z limitem. Operator widzi przyczynę, historię i potrzebną interwencję. |
| W czasie oczekiwania operator wstrzymuje albo anuluje zadanie. Następuje restart i przychodzi spóźnione zdarzenie. | Dyspozycja pozostaje skuteczna. Zdarzenie nie uruchamia wykonawcy. Dotychczasowe skutki pozostają widoczne. |
| Operator odbiera dostęp do źródła, a zgodny host w innym hacie jest wolny. | Zadanie ujawnia brak dostępu w pierwotnym hacie. Praca i jej dane pozostają w jego granicach. |
| Po nocy operator otwiera tablicę bez czytania rozmów. | Dla każdej sprawy potrafi wskazać wynik, powód oczekiwania, kolejną próbę lub decyzję do podjęcia. Żaden przypadek normalnej kontynuacji nie wymaga polecenia „kontynuuj”. |

### Dodatkowe scenariusze po recenzjach

| Scenariusz | Oczekiwany wynik |
|---|---|
| Operator zmienia okres raportu tuż przed oddaniem pliku. | Karta pokazuje zapisaną zmianę i stan jej uwzględnienia. Stary raport pozostaje dostępny. Zadanie zamyka dopiero wynik dla nowego okresu. |
| Host traci kontakt tylko z Hennery i zachowuje połączenie z usługą wysyłkową. Wraca po przydzieleniu następcy. | Następca nie wysyła drugiej kopii. Przy braku gwarancji karta pokazuje niepewność. Anulowanie w trakcie tego zdarzenia blokuje nowe działania i zachowuje informację o pierwszej wysyłce. |
| Po utracie potwierdzenia eksport jest kolejno niewidoczny, niedostępny do odczytu i podobny do innego eksportu. | Każdy nierozstrzygający odczyt zachowuje niepewność. Potwierdzenie konkretnego eksportu pozwala użyć jego wyniku bez ponowienia. |
| Odpowiedź „tak” przychodzi po zmianie odbiorcy, równocześnie ze wstrzymaniem albo przy drugim otwartym pytaniu dotyczącym tego kroku. | Odpowiedź zostaje rozliczona w jej pierwotnym kontekście. Każda nadal obowiązująca blokada zatrzymuje krok. |
| Kolejne sesje naprzemiennie poprawiają i psują ten sam wynik, a między próbami następuje restart. | Po skończonej liczbie prób operator otrzymuje jedną sprawę do decyzji. Widzi, które kryterium nadal nie jest spełnione. |
| Dwa raporty korzystają z jednego eksportu. Operator anuluje pierwszy raport, a sesja składająca drugi znika. | Eksport i drugi raport zachowują właścicieli następnego ruchu. Kolejna próba wykorzystuje gotowe dane i kończy syntezę. |
| W trakcie końcowej oceny część A wraca do poprawki, a część B właśnie uzyskuje akceptację. | Zadanie pozostaje otwarte do chwili, gdy dowody obu części wspólnie spełnią aktualne kryteria. |
| Operator podnosi priorytet sprawy, gdy zajęte są oba miejsca. | Widzi powód oczekiwania. Po zwolnieniu zgodnego miejsca pilna sprawa rusza przed gotowymi sprawami o niższym priorytecie. |
| Po nocy operator chce znaleźć trzy ukończone zadania i dwie nowe blokady spośród piętnastu kart. Po miesiącu szuka wyniku po fragmencie polecenia. | Znajduje zmienione sprawy bez otwierania pozostałych. Odczyt pozostawia pytania otwarte. Wyszukiwanie obejmuje dostępne archiwum. |
| Operator zauważa pominięte źródło po ukończeniu raportu. | Otwiera ponownie tę samą kartę, wskazuje kryterium i zachowuje poprzednią wersję oraz historię poprawki. |
| Jedyna maszyna standardowej instalacji jest wyłączona w chwili zaplanowanej kontroli. | Po uruchomieniu karta pokazuje przekroczony termin, a Hennery sprawdza aktualny warunek i podejmuje właściwy następny ruch. |
| Po pobraniu danych operator cofa upoważnienie do eksportu. Następnie użytkownik traci dostęp do hatu. | Eksport z lokalnej kopii nie rozpoczyna się. Stary odnośnik nie udostępnia użytkownikowi karty, historii ani wyniku. |
| Po zamknięciu sprawy jedyna kopia pliku kolejno staje się niedostępna i zostaje uznana za utraconą. W innym zadaniu plik wygasa zgodnie z polityką. | Karty rozróżniają wszystkie trzy sytuacje, pokazują podstawę historycznego ukończenia i dostępną drogę odzyskania. Żadna z tych zmian sama nie powtarza wysyłki. |

### Przyjęcie opieki i pokrycie projektu

| Scenariusz | Oczekiwany wynik |
|---|---|
| Operator wskazuje dokument będący już w konsultacji. Następnie drugi raz podaje odnośnik z innej sesji. | Wraca do tej samej karty. Ukończone etapy pozostają rozliczone, a właściciel następnego ruchu czeka na wynik konsultacji. |
| Reguła wykrywa eksport jednocześnie z ręcznym zgłoszeniem. Po jej wyłączeniu pojawia się kolejny eksport. | Pierwszy eksport ma jednego opiekuna i zachowuje go po wyłączeniu reguły. Nowy eksport nie tworzy automatycznie zlecenia. |
| Projekt ma zapisane osobne cele przygotowania i dostarczenia raportu. Integracja potwierdza wysłanie, lecz cel wymaga potwierdzenia odbioru. | Karta pokazuje brak dowodu i wskazuje źródło lub osobę potwierdzającą odbiór. Zmiana wzorca w projekcie nie rozszerza upoważnienia aktywnej próby. |
| Recenzent zgłasza poprawkę w zakresie, ponawia ją, a następnie proponuje przebudowę. | Poprawka jest rozliczona raz. Propozycja przebudowy ma jawne rozstrzygnięcie i wymaga decyzji osoby uprawnionej do zmiany zlecenia. |
| W czasie przerwy źródło traci historię części zdarzeń, a integracja traci dostęp do akceptacji. | Widok reguły wskazuje lukę w wykrywaniu. Dotknięte karty pokazują brak obserwacji. System nie deklaruje pełnego pokrycia ani gotowości do scalenia. |
| W kilku sesjach powstaje 12 kwalifikujących się PR-ów. Dwa należą do jednego zlecenia, jeden prowadzi już inny automat, a jeden staje się konfliktowy bez webhooka. W trakcie następuje restart. | Po powrocie można rozliczyć wszystkie 12 obiektów. Dwa pozostają pod wspólną kartą, obca opieka jest widoczna bez konkurencyjnych publikacji, a okresowa kontrola wykrywa konflikt. Dla każdej zmiany widać finisz, właściciela i następny ruch albo potwierdzony wynik. |

### Tickety od zapisu do rozliczenia

| Scenariusz | Oczekiwany wynik |
|---|---|
| Operator wpisuje tytuł pomysłu, a następnie uzupełnia opis i dwa kryteria. | Karta ma stały ID od chwili zapisu. Brak kryterium jest widoczny. Po doprecyzowaniu gotowy ticket podlega przydziałowi. |
| Agent dodaje dziecko i odhacza krok, po czym parkuje się przed otrzymaniem potwierdzenia zapisu. | Ponowienie po restarcie nie mnoży dzieci. Następca widzi odhaczony krok. Dziecko ma własną kartę, a rodzic pokazuje jego faktyczny stan. |
| Lista kroków i dzieci jest ukończona, lecz jedno z dwóch kryteriów rodzica nadal nie ma potwierdzenia. | Rodzic pozostaje otwarty. Karta wskazuje brakujący dowód i właściciela dalszego ruchu. |
| Dwa samodzielne tickety i dziecko mają wspólną etykietę i milestone. Operator przenosi jeden ticket do kolejnego milestone’u. | Filtr etykiety nadal odnajduje wszystkie trzy. Stary milestone obejmuje dwa, nowy jeden. Historia i aktywne przydziały pozostają dostępne. |
| Operator edytuje opis, gdy wykonawca aktualizuje checklistę. Następnie agent proponuje pracę wykraczającą poza zlecenie. | Obie niezależne zmiany są zachowane lub jawnie rozstrzygnięte. Propozycja jest widoczna na liście i oczekuje na upoważnienie. |

## 9. Przekazanie do designu

Design powinien przedstawić pełny przebieg od przyjęcia do zakończenia, sposób rozpoznania zlecenia w rozmowie, reguły przydziału i odzyskiwania oraz interakcje tablicy i karty w stanach niepewności. Powinien określić mierzalne domyślne terminy wykrycia porzuconej pracy i odzyskania przegapionego zdarzenia, zasady limitowania prób oraz dowody wymagane przy poszczególnych typach wyniku. Osobnej decyzji wymaga sposób reprezentowania pracy wieloczęściowej i dostępnego po utracie hosta zapisu postępu. Można wykorzystać doświadczenia prywatnego Work MCP, zachowując możliwość przejścia całego scenariusza na standardowej instalacji.

Design powinien także pokazać włączenie reguły i jej pierwszy przegląd, przejęcie istniejącego obiektu, rozstrzygnięcie konfliktu opiekunów i widoczność luk w obserwacji projektu. Weryfikacja obejmuje nową instalację oraz instalację, w której część pracy prowadzą już inne narzędzia.
