$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
$outDir = Join-Path $PSScriptRoot 'artifacts/fixtures'
New-Item -ItemType Directory -Force -Path $outDir | Out-Null
$font = [Drawing.Font]::new('Malgun Gothic', 28)
$small = [Drawing.Font]::new('Malgun Gothic', 19)
$large = [Drawing.Font]::new('Malgun Gothic', 42)
$cases = @()
try {
    foreach ($category in @('ui', 'table', 'objects', 'temporal')) {
        for ($caseIndex = 0; $caseIndex -lt 5; $caseIndex++) {
            $id = '{0}-{1:00}' -f $category, $caseIndex
            $frames = @()
            for ($step = 0; $step -lt 6; $step++) {
                $bmp = [Drawing.Bitmap]::new(1280,720)
                $g = [Drawing.Graphics]::FromImage($bmp)
                try {
                    $g.Clear([Drawing.Color]::FromArgb(245,247,251))
                    $g.TextRenderingHint = [Drawing.Text.TextRenderingHint]::AntiAliasGridFit
                    $g.FillRectangle([Drawing.Brushes]::MidnightBlue,0,0,1280,80)
                    $g.DrawString('화면 관찰 테스트 / SCREEN OBSERVATION', $font, [Drawing.Brushes]::White, 25,17)
                    $g.DrawString(('Frame {0}    Time 00:00:{1:00}' -f $step,$step), $small, [Drawing.Brushes]::DimGray, 25,665)
                    switch ($category) {
                        'ui' {
                            $code = 'E' + (130 + $caseIndex * 11 + $step)
                            $g.DrawString('파일 저장 결과', $large, [Drawing.Brushes]::Black, 60,125)
                            $g.DrawString('저장에 실패했습니다.', $font, [Drawing.Brushes]::Firebrick, 60,240)
                            $g.DrawString("오류 코드: $code", $large, [Drawing.Brushes]::Black, 60,315)
                            $g.FillRectangle([Drawing.Brushes]::RoyalBlue,60,490,250,75)
                            $g.DrawString('다시 시도', $font, [Drawing.Brushes]::White, 85,500)
                            $g.FillRectangle([Drawing.Brushes]::LightGray,340,490,250,75)
                            $g.DrawString('취소', $font, [Drawing.Brushes]::Black, 410,500)
                            $question = '가장 마지막 화면에 표시된 오류 코드는 무엇인가요?'
                            $answer = $code
                        }
                        'table' {
                            $values = @((110+$caseIndex*7+$step), (240+$caseIndex*5+$step), (380+$caseIndex*3+$step))
                            $g.DrawString('월별 판매 수량', $large, [Drawing.Brushes]::Black, 60,125)
                            for ($row=0;$row -lt 3;$row++) {
                                $y=250+$row*110
                                $g.DrawRectangle([Drawing.Pens]::Gray,70,$y,900,95)
                                $g.DrawString(('{0}월' -f ($row+1)), $font, [Drawing.Brushes]::Black,100,($y+20))
                                $g.DrawString([string]$values[$row], $font, [Drawing.Brushes]::Black,700,($y+20))
                            }
                            $question='가장 마지막 화면의 표에서 2월 판매 수량은 몇 개인가요? 숫자만 답하세요.'
                            $answer=[string]$values[1]
                        }
                        'objects' {
                            $count=2+$caseIndex
                            $g.DrawString('도형 수 세기', $large, [Drawing.Brushes]::Black,60,125)
                            for ($item=0;$item -lt $count;$item++) {
                                $g.FillEllipse([Drawing.Brushes]::RoyalBlue,(65+$item*175),(280+($step%2)*15),100,100)
                            }
                            $g.FillRectangle([Drawing.Brushes]::Crimson,110,470,120,100)
                            $g.FillRectangle([Drawing.Brushes]::ForestGreen,420,470,120,100)
                            $question='가장 마지막 화면에 파란색 원은 모두 몇 개인가요? 숫자만 답하세요.'
                            $answer=[string]$count
                        }
                        'temporal' {
                            $direction=@('오른쪽','왼쪽','아래','위','오른쪽')[$caseIndex]
                            $x=600; $y=340
                            switch ($direction) {
                                '오른쪽' {$x=100+$step*180}
                                '왼쪽' {$x=1000-$step*180}
                                '아래' {$y=200+$step*65}
                                '위' {$y=525-$step*65}
                            }
                            $g.DrawString('움직임 관찰', $large, [Drawing.Brushes]::Black,60,105)
                            $g.FillEllipse([Drawing.Brushes]::RoyalBlue,$x,$y,70,70)
                            $question='제공된 첫 이미지와 마지막 이미지를 비교했을 때 파란 원은 어느 방향으로 이동했나요? 오른쪽, 왼쪽, 위, 아래 중 하나로 답하세요. 이미지가 한 장뿐이면 판단불가로 답하세요.'
                            $answer=$direction
                        }
                    }
                    $name = '{0}-{1}.png' -f $id,$step
                    $bmp.Save((Join-Path $outDir $name),[Drawing.Imaging.ImageFormat]::Png)
                    $frames += $name
                } finally { $g.Dispose(); $bmp.Dispose() }
            }
            $cases += @{id=$id;category=$category;question=$question;answer=$answer;single_frame_answer=$(if ($category -eq 'temporal') {'판단불가'} else {$answer});frames=$frames}
        }
    }
    $json = @{width=1280;height=720;scope='Synthetic screen diagnostic; not natural video or game understanding';cases=$cases} | ConvertTo-Json -Depth 6
    [IO.File]::WriteAllText((Join-Path $outDir 'cases.json'),$json,[Text.UTF8Encoding]::new($false))
} finally { $font.Dispose(); $small.Dispose(); $large.Dispose() }
Write-Output "Generated $($cases.Count) cases and 120 frames."
