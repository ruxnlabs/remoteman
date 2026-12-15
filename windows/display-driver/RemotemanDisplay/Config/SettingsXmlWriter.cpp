#include "DriverSettings.h"

#include "..\Core\DriverState.h"
#include "..\Logging\Logger.h"

#include <wrl/client.h> // ComPtr (ATL is not part of Build Tools)
#include <mutex>
#include <shlwapi.h>
#include <string>
#include <xmllite.h>

using namespace std;

namespace
{
mutex s_xmlWriteMutex;

bool UpdateXmlElementText(const wchar_t *targetElement, const wchar_t *replacementText)
{
	lock_guard<mutex> xmlLock(s_xmlWriteMutex);

	const wstring settingsname = confpath + L"\\vdd_settings.xml";
	Microsoft::WRL::ComPtr<IStream> pFileStream;
	HRESULT hr = SHCreateStreamOnFileEx(settingsname.c_str(), STGM_READWRITE, FILE_ATTRIBUTE_NORMAL, FALSE, nullptr, &pFileStream);
	if (FAILED(hr))
	{
		VDD_LOG_ERROR("UpdatingXML: XML file could not be opened.");
		return false;
	}

	Microsoft::WRL::ComPtr<IXmlReader> pReader;
	hr = CreateXmlReader(__uuidof(IXmlReader), reinterpret_cast<void **>(pReader.GetAddressOf()), nullptr);
	if (FAILED(hr))
	{
		VDD_LOG_ERROR("UpdatingXML: Failed to create XML reader.");
		return false;
	}
	hr = pReader->SetInput(pFileStream.Get());
	if (FAILED(hr))
	{
		VDD_LOG_ERROR("UpdatingXML: Failed to set XML reader input.");
		return false;
	}

	Microsoft::WRL::ComPtr<IStream> pOutFileStream;
	wstring tempFileName = settingsname + L".temp";
	hr = SHCreateStreamOnFileEx(tempFileName.c_str(), STGM_CREATE | STGM_WRITE, FILE_ATTRIBUTE_NORMAL, TRUE, nullptr, &pOutFileStream);
	if (FAILED(hr))
	{
		VDD_LOG_ERROR("UpdatingXML: Failed to create output file stream.");
		return false;
	}

	Microsoft::WRL::ComPtr<IXmlWriter> pWriter;
	hr = CreateXmlWriter(__uuidof(IXmlWriter), reinterpret_cast<void **>(pWriter.GetAddressOf()), nullptr);
	if (FAILED(hr))
	{
		VDD_LOG_ERROR("UpdatingXML: Failed to create XML writer.");
		return false;
	}
	hr = pWriter->SetOutput(pOutFileStream.Get());
	if (FAILED(hr))
	{
		VDD_LOG_ERROR("UpdatingXML: Failed to set XML writer output.");
		return false;
	}
	hr = pWriter->WriteStartDocument(XmlStandalone_Omit);
	if (FAILED(hr))
	{
		VDD_LOG_ERROR("UpdatingXML: Failed to write start of the document.");
		return false;
	}

	XmlNodeType nodeType;
	const wchar_t *pwszLocalName = nullptr;
	const wchar_t *pwszValue = nullptr;
	bool targetElementFound = false;
	bool wroteReplacement = false;

	while (S_OK == pReader->Read(&nodeType))
	{
		switch (nodeType)
		{
		case XmlNodeType_Element:
			if (FAILED(pReader->GetLocalName(&pwszLocalName, nullptr)) || pwszLocalName == nullptr)
			{
				return false;
			}
			{
				const bool isEmpty = pReader->IsEmptyElement() != FALSE;
				pWriter->WriteStartElement(nullptr, pwszLocalName, nullptr);
				if (S_OK == pReader->MoveToFirstAttribute())
				{
					do
					{
						const wchar_t *attrName = nullptr;
						const wchar_t *attrVal = nullptr;
						if (SUCCEEDED(pReader->GetLocalName(&attrName, nullptr)) && attrName &&
						    SUCCEEDED(pReader->GetValue(&attrVal, nullptr)) && attrVal)
						{
							pWriter->WriteAttributeString(nullptr, attrName, nullptr, attrVal);
						}
					} while (S_OK == pReader->MoveToNextAttribute());
					pReader->MoveToElement();
				}
				const bool matched = (wcscmp(pwszLocalName, targetElement) == 0);
				if (isEmpty)
				{
					if (matched)
					{
						pWriter->WriteString(replacementText);
					}
					pWriter->WriteEndElement();
					targetElementFound = false;
					wroteReplacement = false;
				}
				else
				{
					targetElementFound = matched;
					wroteReplacement = false;
				}
			}
			break;

		case XmlNodeType_EndElement:
			if (targetElementFound && !wroteReplacement)
			{
				pWriter->WriteString(replacementText);
			}
			pWriter->WriteEndElement();
			targetElementFound = false;
			wroteReplacement = false;
			break;

		case XmlNodeType_Text:
			if (FAILED(pReader->GetValue(&pwszValue, nullptr)) || pwszValue == nullptr)
			{
				return false;
			}
			if (targetElementFound)
			{
				pWriter->WriteString(replacementText);
				wroteReplacement = true;
				targetElementFound = false;
			}
			else
			{
				pWriter->WriteString(pwszValue);
			}
			break;

		case XmlNodeType_Whitespace:
			if (FAILED(pReader->GetValue(&pwszValue, nullptr)) || pwszValue == nullptr)
			{
				return false;
			}
			pWriter->WriteWhitespace(pwszValue);
			break;

		case XmlNodeType_Comment:
			if (FAILED(pReader->GetValue(&pwszValue, nullptr)) || pwszValue == nullptr)
			{
				return false;
			}
			pWriter->WriteComment(pwszValue);
			break;
		}
	}

	hr = pWriter->WriteEndDocument();
	if (FAILED(hr))
	{
		return false;
	}
	hr = pWriter->Flush();
	if (FAILED(hr))
	{
		return false;
	}

	pFileStream.Reset();
	pOutFileStream.Reset();
	pWriter.Reset();
	pReader.Reset();

	if (!MoveFileExW(tempFileName.c_str(), settingsname.c_str(), MOVEFILE_REPLACE_EXISTING))
	{
		return false;
	}

	return true;
}
}

bool UpdateXmlToggleSetting(bool toggle, const wchar_t *variable)
{
	return UpdateXmlElementText(variable, toggle ? L"true" : L"false");
}

bool UpdateXmlGpuSetting(const wchar_t *gpuName)
{
	// vdd_settings.xml nests the adapter name under <gpu><friendlyname>...</friendlyname></gpu>
	// (matching DriverSettings.cpp).
	return UpdateXmlElementText(L"friendlyname", gpuName);
}

bool UpdateXmlDisplayCountSetting(int displayCount)
{
	const wstring value = to_wstring(displayCount);
	return UpdateXmlElementText(L"count", value.c_str());
}
